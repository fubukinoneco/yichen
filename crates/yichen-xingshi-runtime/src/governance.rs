use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use postgres::{Client, GenericClient, IsolationLevel, Row, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use yichen_postgres_runtime::{MigrationDefinition, MigrationModuleId, MigrationSet};

use crate::store::{
    BEICHEN_NATIVE_STABLE_ENDPOINT as STORE_BEICHEN_NATIVE_STABLE_ENDPOINT,
    PostgresXingshiFormalStore, RuntimeIdentityLookup, RuntimeIdentityResolveRequest,
    RuntimeRelationshipHit,
    YICHEN_NATIVE_INGRESS_DOMAIN as STORE_YICHEN_NATIVE_INGRESS_DOMAIN,
    row_to_runtime_relationship, runtime_identity_account_key,
};
use crate::{XingshiFormalError, XingshiFormalErrorKind};

pub const CORE_ADMIN_GROUP_ID: &str = "PGR_PJ4WTF0WABNMCQFPTHGVE0GR2W";
pub const STRANGER_GROUP_ID: &str = "PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP";
pub const NORMAL_ADMIN_GROUP_ID: &str = "PGR_WVD0EXE06D9D24CDTRYNR2CGSG";
pub const USER_GROUP_ID: &str = "PGR_S1GJRTKJ9FVDTPN6J3Q0HSGNAQ";
pub const BLACKLIST_GROUP_ID: &str = "PGR_69X8V9NE9W1DWMJWWYQKCGJ5NF";
pub const YICHEN_NATIVE_INGRESS_DOMAIN: &str = STORE_YICHEN_NATIVE_INGRESS_DOMAIN;
pub const BEICHEN_NATIVE_STABLE_ENDPOINT: &str = STORE_BEICHEN_NATIVE_STABLE_ENDPOINT;
pub const BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION: u32 = 3;
const MAX_JAVASCRIPT_SAFE_INTEGER: u64 = 9_007_199_254_740_991;

const BEICHEN_GOVERNANCE_SCHEMA_SQL: &str = include_str!("governance_fresh_schema.sql");
const BEICHEN_GOVERNANCE_APPLY_FAILURE_SQL: &str = include_str!("governance_apply_failure_v2.sql");
const BEICHEN_GOVERNANCE_TOOL_APPROVAL_SQL: &str = include_str!("governance_tool_approval_v3.sql");

pub fn beichen_governance_migration_set() -> Result<MigrationSet, XingshiFormalError> {
    MigrationSet::new(
        MigrationModuleId::new("beichen.governance").map_err(|_| integrity_error())?,
        vec![
            MigrationDefinition::new(1, BEICHEN_GOVERNANCE_SCHEMA_SQL)
                .map_err(|_| integrity_error())?,
            MigrationDefinition::new(2, BEICHEN_GOVERNANCE_APPLY_FAILURE_SQL)
                .map_err(|_| integrity_error())?,
            MigrationDefinition::new(3, BEICHEN_GOVERNANCE_TOOL_APPROVAL_SQL)
                .map_err(|_| integrity_error())?,
        ],
    )
    .map_err(|_| integrity_error())
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum HardPermission {
    #[serde(rename = "group.policy.manage")]
    GroupPolicyManage,
    #[serde(rename = "group.membership.assign")]
    GroupMembershipAssign,
    #[serde(rename = "memory.privileged_maintain")]
    MemoryPrivilegedMaintain,
    #[serde(rename = "connector.manage")]
    ConnectorManage,
    #[serde(rename = "restricted_data.access")]
    RestrictedDataAccess,
    #[serde(rename = "automation.manage")]
    AutomationManage,
    #[serde(rename = "workspace.write")]
    WorkspaceWrite,
    #[serde(rename = "process.control")]
    ProcessControl,
    #[serde(rename = "external.publish")]
    ExternalPublish,
    #[serde(rename = "thread.cross_control")]
    ThreadCrossControl,
    #[serde(rename = "system.maintenance")]
    SystemMaintenance,
    #[serde(rename = "system.settings")]
    SystemSettings,
}

impl HardPermission {
    pub const ALL: [Self; 12] = [
        Self::GroupPolicyManage,
        Self::GroupMembershipAssign,
        Self::MemoryPrivilegedMaintain,
        Self::ConnectorManage,
        Self::RestrictedDataAccess,
        Self::AutomationManage,
        Self::WorkspaceWrite,
        Self::ProcessControl,
        Self::ExternalPublish,
        Self::ThreadCrossControl,
        Self::SystemMaintenance,
        Self::SystemSettings,
    ];

    /// Permissions that may be assigned to a non-core permission group.
    ///
    /// Formal-memory maintenance is intentionally retained in `ALL` for
    /// persisted-contract compatibility, but it is provided by the protected
    /// native-password path rather than a group checkbox.
    pub const ASSIGNABLE: [Self; 11] = [
        Self::GroupPolicyManage,
        Self::GroupMembershipAssign,
        Self::ConnectorManage,
        Self::RestrictedDataAccess,
        Self::AutomationManage,
        Self::WorkspaceWrite,
        Self::ProcessControl,
        Self::ExternalPublish,
        Self::ThreadCrossControl,
        Self::SystemMaintenance,
        Self::SystemSettings,
    ];

    #[must_use]
    pub const fn as_contract_str(self) -> &'static str {
        match self {
            Self::GroupPolicyManage => "group.policy.manage",
            Self::GroupMembershipAssign => "group.membership.assign",
            Self::MemoryPrivilegedMaintain => "memory.privileged_maintain",
            Self::ConnectorManage => "connector.manage",
            Self::RestrictedDataAccess => "restricted_data.access",
            Self::AutomationManage => "automation.manage",
            Self::WorkspaceWrite => "workspace.write",
            Self::ProcessControl => "process.control",
            Self::ExternalPublish => "external.publish",
            Self::ThreadCrossControl => "thread.cross_control",
            Self::SystemMaintenance => "system.maintenance",
            Self::SystemSettings => "system.settings",
        }
    }

    const fn column(self) -> &'static str {
        match self {
            Self::GroupPolicyManage => "group_policy_manage",
            Self::GroupMembershipAssign => "group_membership_assign",
            Self::MemoryPrivilegedMaintain => "memory_privileged_maintain",
            Self::ConnectorManage => "connector_manage",
            Self::RestrictedDataAccess => "restricted_data_access",
            Self::AutomationManage => "automation_manage",
            Self::WorkspaceWrite => "workspace_write",
            Self::ProcessControl => "process_control",
            Self::ExternalPublish => "external_publish",
            Self::ThreadCrossControl => "thread_cross_control",
            Self::SystemMaintenance => "system_maintenance",
            Self::SystemSettings => "system_settings",
        }
    }
}

impl FromStr for HardPermission {
    type Err = XingshiFormalError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "group.policy.manage" => Ok(Self::GroupPolicyManage),
            "group.membership.assign" => Ok(Self::GroupMembershipAssign),
            "memory.privileged_maintain" => Ok(Self::MemoryPrivilegedMaintain),
            "connector.manage" => Ok(Self::ConnectorManage),
            "restricted_data.access" => Ok(Self::RestrictedDataAccess),
            "automation.manage" => Ok(Self::AutomationManage),
            "workspace.write" => Ok(Self::WorkspaceWrite),
            "process.control" => Ok(Self::ProcessControl),
            "external.publish" => Ok(Self::ExternalPublish),
            "thread.cross_control" => Ok(Self::ThreadCrossControl),
            "system.maintenance" => Ok(Self::SystemMaintenance),
            "system.settings" => Ok(Self::SystemSettings),
            _ => Err(invalid_request()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceGroupProjection {
    pub group_id: String,
    pub group_name: String,
    pub soft_prompt_description: String,
    pub group_revision: u64,
    pub governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceAuthorizationDecision {
    pub allowed: bool,
    pub group_id: String,
    pub group_revision: u64,
    pub governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SequenceRevisionAuthority {
    pub kind: &'static str,
    pub principal_id: String,
    pub governance_revision: u64,
    pub authority_sha256: String,
    pub credential_revision: Option<u64>,
    pub record_revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalCoreAdminStatus {
    Pending,
    Active,
    Removed,
}

impl ExternalCoreAdminStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Active => "active",
            Self::Removed => "removed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceCredentialState {
    Ready,
    Locked,
    Revoked,
}

impl GovernanceCredentialState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Locked => "locked",
            Self::Revoked => "revoked",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalCoreAdminRecord {
    pub identity_person_id: String,
    pub person_id: String,
    pub status: ExternalCoreAdminStatus,
    pub credential_state: GovernanceCredentialState,
    pub credential_record_id: String,
    pub credential_revision: u64,
    pub record_revision: u64,
    pub governance_revision: u64,
}

impl ExternalCoreAdminRecord {
    #[must_use]
    pub const fn snapshot_eligible(&self) -> bool {
        matches!(self.status, ExternalCoreAdminStatus::Active)
    }

    #[must_use]
    pub const fn may_cast_vote(&self) -> bool {
        self.snapshot_eligible()
            && matches!(self.credential_state, GovernanceCredentialState::Ready)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpsertExternalCoreAdminRequest {
    pub identity_person_id: String,
    pub person_id: String,
    pub status: ExternalCoreAdminStatus,
    pub credential_state: GovernanceCredentialState,
    pub credential_record_id: String,
    pub credential_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionGroupRecord {
    pub group_id: String,
    pub display_name: String,
    pub soft_prompt_description: String,
    pub builtin_kind: Option<String>,
    pub hard_permissions: BTreeSet<HardPermission>,
    pub group_revision: u64,
    pub governance_revision: u64,
}

/// Exact database-backed page used by the settings UI. The legacy list
/// methods remain available for callers that intentionally request a bounded
/// snapshot rather than an interactive page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceSettingsPage<T> {
    pub records: Vec<T>,
    pub total: u64,
    pub offset: u64,
    pub limit: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatePermissionGroupRequest {
    pub actor_person_id: String,
    pub group_id: String,
    pub display_name: String,
    pub soft_prompt_description: String,
    pub hard_permissions: BTreeSet<HardPermission>,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePermissionGroupRequest {
    pub actor_person_id: String,
    pub group_id: String,
    pub display_name: String,
    pub soft_prompt_description: String,
    pub hard_permissions: BTreeSet<HardPermission>,
    pub expected_group_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletePermissionGroupRequest {
    pub actor_person_id: String,
    pub group_id: String,
    pub expected_group_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssignPersonGroupRequest {
    pub actor_person_id: String,
    pub workspace_id: String,
    pub target_person_id: String,
    pub target_group_id: String,
    pub expected_relationship_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallationRootBinding {
    pub yichen_identity_id: String,
    pub workspace_id: String,
    pub person_id: String,
    pub governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootstrapInstallationRootRequest {
    pub yichen_identity_id: String,
    pub workspace_id: String,
    pub person_id: String,
    pub account_name: String,
    pub display_name: String,
    pub credential_record_id: String,
    pub credential_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapObjectiveRepairDisposition {
    AlreadyEmpty,
    VerifiedGeneratedValues,
    ObjectiveValuesNotGenerated,
    ExplicitObjectiveWrite,
    RestoredWorkspace,
    HistoryLimitExceeded,
    GenesisUnavailable,
    UnverifiedTransition,
    CurrentTailMismatch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindNativePrincipalRequest {
    pub actor_person_id: String,
    pub workspace_id: String,
    pub target_person_id: String,
    pub native_principal_id: String,
    pub expected_relationship_revision: u64,
    pub expected_governance_revision: u64,
}

/// Host-only alias enrollment after the caller's native binding and the
/// advertised server owner membership have both been authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindVerifiedChannelAccountRequest {
    pub actor_person_id: String,
    pub workspace_id: String,
    pub target_person_id: String,
    pub ingress_domain: String,
    pub stable_endpoint: String,
    pub account_id: String,
    pub nicknames: Vec<String>,
    pub attributes: BTreeMap<String, Vec<String>>,
    pub expected_relationship_revision: u64,
    pub expected_governance_revision: u64,
}

/// Native host only: the caller has read one issued HUMAN event's frozen
/// person/device/source from the conversation owner, not from caller JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindVerifiedPersonalChannelAliasesRequest {
    pub workspace_id: String,
    pub person_id: String,
    pub framework_workspace_id: String,
    pub host_native_principal_id: String,
    pub event_native_principal_id: String,
    pub event_id: String,
    pub expected_relationship_revision: u64,
    pub expected_governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativePrincipalBindingReceipt {
    pub person_id: String,
    pub account_key: String,
    pub relationship_revision: u64,
    pub governance_revision: u64,
}

/// Current compare-and-swap target for binding one verified native principal
/// to the already initialized local core person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativePrincipalBindingTarget {
    pub person_id: String,
    pub relationship_revision: u64,
    pub governance_revision: u64,
}

/// Read parameters from the host's already authenticated native/run owner.
/// These strings are not authentication evidence. The caller must retain and
/// revalidate its sealed event, source, session and native identity basis.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadCurrentInstallationPersonRequest {
    pub workspace_id: String,
    /// Already-bound current host device, not necessarily the bootstrap device.
    pub host_native_principal_id: String,
    pub exact_channel: Option<RuntimeIdentityResolveRequest>,
}

/// Existing root policy read in one snapshot, not a new channel association or
/// native-management grant. Re-read it for each current-authority check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CurrentInstallationPersonRead {
    pub root: InstallationRootBinding,
    pub profile: RuntimeRelationshipHit,
    pub group: GovernanceGroupProjection,
}

#[derive(Clone)]
struct CurrentInstallationPersonSnapshot {
    read: CurrentInstallationPersonRead,
    active_target: NativePrincipalBindingTarget,
    native_account_key: String,
    native_account_value: String,
    native_record_id: String,
    native_person_id: String,
    core_identity_person_id: String,
    core_record_revision: i64,
    core_credential_revision: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelIdentityAction {
    List,
    Add,
    Remove,
    Replace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManageOwnChannelIdentitiesRequest {
    pub actor_person_id: String,
    pub action: ChannelIdentityAction,
    pub bot_qq: Option<String>,
    pub owner_qq_id: Option<String>,
    pub replacement_bot_qq: Option<String>,
    pub replacement_owner_qq_id: Option<String>,
    pub audit_nonce: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelIdentity {
    pub bot_qq: String,
    pub owner_qq_id: String,
    pub account_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManageOwnChannelIdentitiesReceipt {
    pub person_id: String,
    pub identities: Vec<ChannelIdentity>,
    pub changed: bool,
    pub relationship_revision: u64,
    pub governance_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceProposalKind {
    AddExternalCoreAdmin,
    RemoveExternalCoreAdmin,
    PersonaUpdate,
    WorkModeUpdate,
    CanvasReplace,
    BeichenCoreSwitch,
}

impl GovernanceProposalKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::AddExternalCoreAdmin => "add_external_core_admin",
            Self::RemoveExternalCoreAdmin => "remove_external_core_admin",
            Self::PersonaUpdate => "persona_update",
            Self::WorkModeUpdate => "work_mode_update",
            Self::CanvasReplace => "canvas_replace",
            Self::BeichenCoreSwitch => "beichen_core_switch",
        }
    }
}

impl FromStr for GovernanceProposalKind {
    type Err = XingshiFormalError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "add_external_core_admin" => Ok(Self::AddExternalCoreAdmin),
            "remove_external_core_admin" => Ok(Self::RemoveExternalCoreAdmin),
            "persona_update" => Ok(Self::PersonaUpdate),
            "work_mode_update" => Ok(Self::WorkModeUpdate),
            "canvas_replace" => Ok(Self::CanvasReplace),
            "beichen_core_switch" => Ok(Self::BeichenCoreSwitch),
            _ => Err(invalid_request()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceVoteDecision {
    Yes,
    No,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceReauthPurpose {
    Vote,
    OverrideContentAdopt,
}

impl GovernanceVoteDecision {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::No => "no",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceProposalState {
    Pending,
    Approved,
    Rejected,
    Expired,
    Invalidated,
    Applying,
    Applied,
    ApplyFailed,
}

impl GovernanceProposalState {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Expired => "expired",
            Self::Invalidated => "invalidated",
            Self::Applying => "applying",
            Self::Applied => "applied",
            Self::ApplyFailed => "apply_failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GovernanceVoteRule {
    Unanimous,
    StrictTwoThirds,
    AllVotersMajority,
}

impl GovernanceVoteRule {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unanimous => "unanimous",
            Self::StrictTwoThirds => "strict_two_thirds",
            Self::AllVotersMajority => "all_voters_majority",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateGovernanceProposalRequest {
    pub kind: GovernanceProposalKind,
    pub reason: String,
    pub candidate_ref: String,
    pub candidate_sha256: String,
    pub candidate_byte_length: u64,
    pub base_revision: String,
    pub target_person_id: Option<String>,
    pub target_identity_person_id: Option<String>,
    pub desired_beichen_core_enabled: Option<bool>,
    pub removal_destination_group_id: Option<String>,
    pub requested_by_person_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForceActivateExternalCoreRequest {
    pub actor_person_id: String,
    pub target_person_id: String,
    pub credential_record_id: String,
    pub credential_revision: u64,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceVoterSnapshot {
    pub principal_kind: String,
    pub principal_id: String,
    pub ordinal: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceVoteRecord {
    pub principal_kind: String,
    pub principal_id: String,
    pub decision: GovernanceVoteDecision,
    pub cast_at_unix_ms: u64,
    pub reauth_receipt_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceProposalRecord {
    pub proposal_id: String,
    pub kind: GovernanceProposalKind,
    pub target_person_id: Option<String>,
    pub target_identity_person_id: Option<String>,
    pub desired_beichen_core_enabled: Option<bool>,
    pub removal_destination_group_id: Option<String>,
    pub reason: String,
    pub candidate_ref: String,
    pub candidate_sha256: String,
    pub candidate_byte_length: u64,
    pub base_revision: String,
    pub governance_revision: u64,
    pub vote_rule: GovernanceVoteRule,
    pub required_approvals: Option<u32>,
    pub state: GovernanceProposalState,
    pub created_at_unix_ms: u64,
    pub deadline_at_unix_ms: u64,
    pub voters: Vec<GovernanceVoterSnapshot>,
    pub votes: Vec<GovernanceVoteRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnrollPendingExternalCoreRequest {
    pub yichen_identity_id: String,
    pub proposal_id: String,
    pub person_id: String,
    pub credential_record_id: String,
    pub credential_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedExternalVoteReceipt {
    pub receipt_id: String,
    pub person_id: String,
    pub proposal_id: String,
    pub candidate_sha256: String,
    pub purpose: GovernanceReauthPurpose,
    pub decision: GovernanceVoteDecision,
    pub credential_revision: u64,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceApplyCommand {
    pub proposal_id: String,
    pub kind: GovernanceProposalKind,
    pub candidate_ref: String,
    pub candidate_sha256: String,
    pub candidate_byte_length: u64,
    pub base_revision: String,
    pub governance_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceBeichenVoteOutcome {
    pub proposal: GovernanceProposalRecord,
    pub apply_command: Option<GovernanceApplyCommand>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceOverrideAdoptionOutcome {
    pub proposal: GovernanceProposalRecord,
    pub apply_command: GovernanceApplyCommand,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordGovernanceApplyReceiptRequest {
    pub proposal_id: String,
    pub candidate_sha256: String,
    pub governance_revision: u64,
    pub applied: bool,
    pub owner_receipt_sha256: String,
    pub failure_code: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GovernanceApplyReceiptRecord {
    pub proposal_id: String,
    pub receipt_id: String,
    pub candidate_sha256: String,
    pub governance_revision: u64,
    pub applied: bool,
    pub owner_receipt_sha256: String,
    #[serde(default)]
    pub failure_code: Option<String>,
}

pub struct PostgresGovernanceStore {
    client: Mutex<Client>,
}

const GROUP_SELECT_COLUMNS: &str =
    "groups.group_id, groups.display_name, groups.soft_prompt_description,
     groups.builtin_kind, groups.group_revision, groups.group_policy_manage,
     groups.group_membership_assign, groups.memory_privileged_maintain,
     groups.connector_manage, groups.restricted_data_access,
     groups.automation_manage, groups.workspace_write, groups.process_control,
     groups.external_publish,
     groups.thread_cross_control, groups.system_maintenance, groups.system_settings";

static GOVERNANCE_PROPOSAL_ID_SEQUENCE: AtomicU64 = AtomicU64::new(1);

pub fn new_permission_group_id() -> Result<String, XingshiFormalError> {
    new_crockford_id("PGR_")
}

pub fn new_person_id() -> Result<String, XingshiFormalError> {
    loop {
        let person_id = new_crockford_id("PID_")?;
        if !crate::self_identity::is_self_person(&person_id) {
            return Ok(person_id);
        }
    }
}

fn new_crockford_id(prefix: &str) -> Result<String, XingshiFormalError> {
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

    let mut random = [0_u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable))?;
    let mut value = u128::from_be_bytes(random);
    let mut encoded = [b'0'; 26];
    for character in encoded.iter_mut().rev() {
        *character = CROCKFORD[(value & 0x1f) as usize];
        value >>= 5;
    }
    let encoded = std::str::from_utf8(&encoded).map_err(|_| integrity_error())?;
    Ok(format!("{prefix}{encoded}"))
}

impl PostgresGovernanceStore {
    /// Hold the original governance and exact identity rows through one
    /// already-staged local Sequence publication admission. The callback
    /// must not perform another governance read or a remote/runtime policy check.
    pub fn with_sequence_revision_authority<T>(
        &self, identity: &RuntimeIdentityResolveRequest, software: bool,
        publish: impl FnOnce(SequenceRevisionAuthority) -> T,
    ) -> Result<T, XingshiFormalError> {
        if identity.ingress_domain != YICHEN_NATIVE_INGRESS_DOMAIN || identity.stable_endpoint != BEICHEN_NATIVE_STABLE_ENDPOINT {
            return Err(invalid_request());
        }
        let denied = || XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition);
        let mut client = self.try_client()?;
        let mut tx = client.transaction().map_err(storage)?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='1600ms'; SET LOCAL lock_timeout='100ms'")
            .map_err(storage)?;
        let governance = tx.query_one("SELECT revision, beichen_core_enabled, xmin::text AS version
            FROM beichen_governance.governance_state
            WHERE singleton FOR SHARE", &[]).map_err(storage)?;
        let governance_revision = positive_u64(governance.get("revision"))?;
        // Row versions are volatile evidence, not business revisions. Online
        // repair can restore an old business revision but inserts a new tuple.
        let version: &str = governance.get("version");
        let (kind, principal_id, authority_sha256, credential_revision, record_revision) = if software {
            if !governance.get::<_, bool>("beichen_core_enabled") {
                return Err(denied());
            }
            let group = tx.query_opt("SELECT xmin::text FROM beichen_governance.permission_groups WHERE group_id=$1
                AND system_settings AND workspace_write FOR SHARE", &[&CORE_ADMIN_GROUP_ID])
                .map_err(storage)?.ok_or_else(denied)?;
            let stamp = sha256_fields(&["beichen", &identity.workspace_id, "governance_state", version,
                "permission_group", CORE_ADMIN_GROUP_ID, group.get(0)]);
            ("beichen", "beichen".to_owned(), stamp, None, None)
        } else {
            let keys = PostgresXingshiFormalStore::runtime_identity_request_account_keys(identity)?;
            let resolved = PostgresXingshiFormalStore::lookup_runtime_identity_with_client(&mut tx, identity, keys)?
                .into_resolution()?.ok_or_else(denied)?;
            if resolved.permission_group_id != CORE_ADMIN_GROUP_ID {
                return Err(denied());
            }
            crate::self_identity::require_ordinary_person(&resolved.person_id)?;
            let row = tx.query_opt("SELECT c.credential_revision, c.record_revision,
                    r.xmin::text AS relationship_version, i.xmin::text AS identity_version,
                    b.xmin::text AS binding_version, c.xmin::text AS credential_version, g.xmin::text AS group_version
                FROM yichen_xingshi.relationship_records AS r
                JOIN yichen_xingshi.relationship_person_identity_registry AS i USING(workspace_id, person_id)
                JOIN yichen_xingshi.relationship_account_bindings AS b USING(workspace_id, record_id, person_id)
                JOIN beichen_governance.external_core_admins AS c USING(person_id)
                JOIN beichen_governance.permission_groups AS g ON g.group_id=r.permission_group_id
                WHERE r.workspace_id=$1 AND r.record_id=$2 AND r.person_id=$3 AND b.account_key=$4 AND b.account_value=$5
                    AND r.channel_identity_index_json ->> $4 = $5 AND i.lifecycle_status='active'
                    AND c.status='active' AND c.credential_state='ready'
                    AND g.group_id=$6 AND g.system_settings AND g.workspace_write
                FOR SHARE OF r,i,b,c,g",
                &[&identity.workspace_id, &resolved.record_id, &resolved.person_id, &resolved.account_key,
                  &identity.channel_account_id, &CORE_ADMIN_GROUP_ID]).map_err(storage)?.ok_or_else(denied)?;
            let stamp = sha256_fields(&["person", &identity.workspace_id, "governance_state", version,
                "relationship", &resolved.record_id, row.get("relationship_version"),
                "active_identity", &resolved.person_id, row.get("identity_version"),
                "native_binding", &resolved.account_key, row.get("binding_version"),
                "core_credential", &resolved.person_id, row.get("credential_version"),
                "permission_group", CORE_ADMIN_GROUP_ID, row.get("group_version")]);
            ("person", resolved.person_id, stamp, Some(positive_u64(row.get("credential_revision"))?),
                Some(positive_u64(row.get("record_revision"))?))
        };
        let result = publish(SequenceRevisionAuthority {
            kind, principal_id, governance_revision, authority_sha256, credential_revision, record_revision,
        });
        tx.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn beichen_core_status(&self) -> Result<(bool, u64), XingshiFormalError> {
        let row = self.client()?.query_one(
            "SELECT beichen_core_enabled, revision FROM beichen_governance.governance_state WHERE singleton",
            &[],
        ).map_err(storage)?;
        Ok((row.get("beichen_core_enabled"), positive_u64(row.get("revision"))?))
    }

    pub fn tool_auto_approve(&self) -> Result<bool, XingshiFormalError> {
        self.client()?
            .query_one(
                "SELECT tool_auto_approve FROM beichen_governance.governance_state WHERE singleton",
                &[],
            )
            .map(|row| row.get("tool_auto_approve"))
            .map_err(storage)
    }

    pub fn set_tool_auto_approve_override(
        &self,
        actor_person_id: &str,
        enabled: bool,
        reason: &str,
    ) -> Result<u64, XingshiFormalError> {
        validate_person_id(actor_person_id)?;
        validate_group_text(reason, 2_048, false)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        require_installation_root_actor(&mut transaction, actor_person_id)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        let current: bool = transaction
            .query_one(
                "SELECT tool_auto_approve FROM beichen_governance.governance_state WHERE singleton",
                &[],
            )
            .map_err(storage)?
            .get("tool_auto_approve");
        if current == enabled {
            transaction.commit().map_err(storage)?;
            return positive_u64(current_revision);
        }
        let next = advance_governance_revision(&mut transaction, current_revision)?;
        transaction.execute(
            "UPDATE beichen_governance.governance_state SET tool_auto_approve=$1 WHERE singleton",
            &[&enabled],
        ).map_err(storage)?;
        insert_override_event(
            &mut transaction,
            actor_person_id,
            "set_tool_auto_approve",
            None,
            reason,
            next,
        )?;
        transaction.commit().map_err(storage)?;
        positive_u64(next)
    }

    pub fn set_beichen_core_enabled_override(
        &self,
        actor_person_id: &str,
        enabled: bool,
        reason: &str,
    ) -> Result<u64, XingshiFormalError> {
        validate_person_id(actor_person_id)?;
        validate_group_text(reason, 2_048, false)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        require_installation_root_actor(&mut transaction, actor_person_id)?;
        let (current_revision, current_enabled) = lock_governance_state(&mut transaction)?;
        if current_enabled == enabled {
            transaction.commit().map_err(storage)?;
            return positive_u64(current_revision);
        }
        let next = current_revision
            .checked_add(1)
            .ok_or_else(integrity_error)?;
        transaction
            .execute(
                "UPDATE beichen_governance.governance_state
                 SET beichen_core_enabled=$1, revision=$2, updated_at=now()
                 WHERE singleton AND revision=$3",
                &[&enabled, &next, &current_revision],
            )
            .map_err(storage)?;
        insert_override_event(
            &mut transaction,
            actor_person_id,
            "set_beichen_core_enabled",
            None,
            reason,
            next,
        )?;
        transaction.commit().map_err(storage)?;
        positive_u64(next)
    }

    pub fn force_activate_external_core_admin(
        &self,
        request: &ForceActivateExternalCoreRequest,
    ) -> Result<ExternalCoreAdminRecord, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        validate_person_id(&request.target_person_id)?;
        validate_credential_record_id(&request.credential_record_id)?;
        validate_group_text(&request.reason, 2_048, false)?;
        if request.credential_revision == 0 || request.actor_person_id == request.target_person_id {
            return Err(invalid_request());
        }
        let credential_revision =
            i64::try_from(request.credential_revision).map_err(|_| invalid_request())?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        require_installation_root_actor(&mut transaction, &request.actor_person_id)?;
        let (current_revision, _) = lock_governance_state(&mut transaction)?;
        ensure_active_person_exists(&mut transaction, &request.target_person_id)?;
        let identity_person_id =
            native_identity_for_core_target(&mut transaction, &request.target_person_id)?;
        if transaction
            .query_opt(
                "SELECT 1 FROM beichen_governance.external_core_admins
                 WHERE person_id=$1 OR identity_person_id=$2",
                &[&request.target_person_id, &identity_person_id],
            )
            .map_err(storage)?
            .is_some()
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let workspace_id = transaction
            .query_one(
                "SELECT workspace_id FROM beichen_governance.installation_root_binding
                 WHERE singleton",
                &[],
            )
            .map_err(storage)?
            .get::<_, String>("workspace_id");
        bind_frozen_enrollment_native_principal(
            &mut transaction,
            &workspace_id,
            &request.target_person_id,
            &identity_person_id,
            "root-override",
        )?;
        let relationship = transaction
            .query_one(
                "SELECT workspace_id, revision FROM yichen_xingshi.relationship_records
                 WHERE person_id=$1 FOR UPDATE",
                &[&request.target_person_id],
            )
            .map_err(storage)?;
        update_relationship_group(
            &mut transaction,
            &relationship.get::<_, String>("workspace_id"),
            &request.target_person_id,
            CORE_ADMIN_GROUP_ID,
            relationship.get("revision"),
        )?;
        let row = transaction
            .query_one(
                "INSERT INTO beichen_governance.external_core_admins (
                    identity_person_id, person_id, status, credential_state,
                    credential_record_id, credential_revision, record_revision,
                    created_at, updated_at
                 ) VALUES ($1,$2,'active','ready',$3,$4,1,now(),now())
                 RETURNING identity_person_id, person_id, status, credential_state,
                    credential_record_id, credential_revision, record_revision",
                &[
                    &identity_person_id,
                    &request.target_person_id,
                    &request.credential_record_id,
                    &credential_revision,
                ],
            )
            .map_err(storage)?;
        let next = advance_governance_revision(&mut transaction, current_revision)?;
        insert_override_event(
            &mut transaction,
            &request.actor_person_id,
            "force_add_external_core_admin",
            Some(&request.target_person_id),
            &request.reason,
            next,
        )?;
        transaction.commit().map_err(storage)?;
        let mut record = row_to_external_core_without_governance(&row)?;
        record.governance_revision = positive_u64(next)?;
        Ok(record)
    }

    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client: Mutex::new(client),
        }
    }

    pub fn project_group(
        &self,
        group_id: &str,
    ) -> Result<Option<GovernanceGroupProjection>, XingshiFormalError> {
        validate_group_id(group_id)?;
        let mut rows = self
            .client()?
            .query(
                "SELECT groups.group_id, groups.display_name,
                        groups.soft_prompt_description, groups.group_revision,
                        state.revision AS governance_revision
                 FROM beichen_governance.permission_groups AS groups
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton AND groups.group_id = $1
                 LIMIT 2",
                &[&group_id],
            )
            .map_err(storage)?;
        if rows.len() > 1 {
            return Err(integrity_error());
        }
        rows.pop().as_ref().map(row_to_projection).transpose()
    }

    pub fn authorize_person_effect(
        &self,
        workspace_id: &str,
        person_id: &str,
        permission: HardPermission,
    ) -> Result<GovernanceAuthorizationDecision, XingshiFormalError> {
        validate_identifier(workspace_id, 160)?;
        validate_person_id(person_id)?;
        crate::self_identity::require_ordinary_person(person_id)?;
        let permission_column = permission.column();
        let statement = format!(
            "SELECT relationship.permission_group_id, groups.group_revision,
                    state.revision AS governance_revision,
                    CASE
                        WHEN relationship.permission_group_id = '{CORE_ADMIN_GROUP_ID}' THEN
                            groups.{permission_column}
                            AND core.status = 'active'
                            AND core.credential_state = 'ready'
                        WHEN core.status = 'active' THEN false
                        ELSE groups.{permission_column}
                    END AS allowed
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             JOIN beichen_governance.permission_groups AS groups
               ON groups.group_id = relationship.permission_group_id
             LEFT JOIN beichen_governance.external_core_admins AS core
               ON core.person_id = relationship.person_id
             CROSS JOIN beichen_governance.governance_state AS state
             WHERE state.singleton
               AND relationship.workspace_id = $1
               AND relationship.person_id = $2
             LIMIT 2"
        );
        let mut rows = self
            .client()?
            .query(&statement, &[&workspace_id, &person_id])
            .map_err(storage)?;
        if rows.len() != 1 {
            return Err(integrity_error());
        }
        decision_from_row(rows.pop().as_ref().ok_or_else(integrity_error)?)
    }

    pub fn authorize_beichen_effect(
        &self,
        permission: HardPermission,
    ) -> Result<GovernanceAuthorizationDecision, XingshiFormalError> {
        let permission_column = permission.column();
        let statement = format!(
            "SELECT groups.group_id AS permission_group_id, groups.group_revision,
                    state.revision AS governance_revision,
                    (state.beichen_core_enabled AND groups.{permission_column}) AS allowed
             FROM beichen_governance.governance_state AS state
             JOIN beichen_governance.permission_groups AS groups
               ON groups.group_id = $1
             WHERE state.singleton
             LIMIT 2"
        );
        let mut rows = self
            .client()?
            .query(&statement, &[&CORE_ADMIN_GROUP_ID])
            .map_err(storage)?;
        if rows.len() != 1 {
            return Err(integrity_error());
        }
        decision_from_row(rows.pop().as_ref().ok_or_else(integrity_error)?)
    }

    pub fn list_permission_groups(&self) -> Result<Vec<PermissionGroupRecord>, XingshiFormalError> {
        self.client()?
            .query(
                &format!(
                    "SELECT {GROUP_SELECT_COLUMNS}, state.revision AS governance_revision
                     FROM beichen_governance.permission_groups AS groups
                     CROSS JOIN beichen_governance.governance_state AS state
                     WHERE state.singleton ORDER BY groups.group_id"
                ),
                &[],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_permission_group)
            .collect()
    }

    pub fn permission_groups_page(
        &self,
        limit: u32,
        offset: u64,
    ) -> Result<GovernanceSettingsPage<PermissionGroupRecord>, XingshiFormalError> {
        let (limit_i64, offset_i64) = governance_settings_page_bounds(limit, offset)?;
        let mut client = self.client()?;
        let total = count_governance_rows(
            &mut *client,
            "SELECT count(*) FROM beichen_governance.permission_groups",
        )?;
        require_page_offset(total, offset)?;
        let records = client
            .query(
                &format!(
                    "SELECT {GROUP_SELECT_COLUMNS}, state.revision AS governance_revision
                     FROM beichen_governance.permission_groups AS groups
                     CROSS JOIN beichen_governance.governance_state AS state
                     WHERE state.singleton
                     ORDER BY groups.group_id
                     LIMIT $1 OFFSET $2"
                ),
                &[&limit_i64, &offset_i64],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_permission_group)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(GovernanceSettingsPage {
            records,
            total,
            offset,
            limit,
        })
    }

    pub fn create_permission_group(
        &self,
        request: &CreatePermissionGroupRequest,
    ) -> Result<PermissionGroupRecord, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        validate_group_id(&request.group_id)?;
        validate_group_text(&request.display_name, 128, false)?;
        validate_group_text(&request.soft_prompt_description, 1_024, true)?;
        if is_fixed_group(&request.group_id) || request.expected_governance_revision == 0 {
            return Err(invalid_request());
        }
        require_assignable_permissions(&request.hard_permissions)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        require_expected_revision(current_revision, request.expected_governance_revision)?;
        let actor_group = require_person_permission(
            &mut transaction,
            &request.actor_person_id,
            HardPermission::GroupPolicyManage,
        )?;
        require_permission_subset(&mut transaction, &actor_group, &request.hard_permissions)?;
        let values = permission_values(&request.hard_permissions);
        let row = transaction
            .query_one(
                "INSERT INTO beichen_governance.permission_groups (
                    group_id, display_name, soft_prompt_description, builtin_kind,
                    group_revision, group_policy_manage, group_membership_assign,
                    memory_privileged_maintain, connector_manage, restricted_data_access,
                    automation_manage, workspace_write, process_control, external_publish,
                    thread_cross_control,
                    system_maintenance, system_settings
                 ) VALUES (
                    $1, $2, $3, NULL, 1, $4, $5, $6, $7, $8, $9, $10,
                    $11, $12, $13, $14, $15
                 ) RETURNING group_id, display_name, soft_prompt_description,
                    builtin_kind, group_revision, group_policy_manage,
                    group_membership_assign, memory_privileged_maintain,
                    connector_manage, restricted_data_access, automation_manage,
                    workspace_write, process_control, external_publish, thread_cross_control,
                    system_maintenance, system_settings",
                &[
                    &request.group_id,
                    &request.display_name.trim(),
                    &request.soft_prompt_description.trim(),
                    &values[0],
                    &values[1],
                    &values[2],
                    &values[3],
                    &values[4],
                    &values[5],
                    &values[6],
                    &values[7],
                    &values[8],
                    &values[9],
                    &values[10],
                    &values[11],
                ],
            )
            .map_err(storage)?;
        let next_revision = advance_governance_revision(&mut transaction, current_revision)?;
        transaction.commit().map_err(storage)?;
        let mut group = row_to_permission_group_without_governance(&row)?;
        group.governance_revision = positive_u64(next_revision)?;
        Ok(group)
    }

    pub fn update_permission_group(
        &self,
        request: &UpdatePermissionGroupRequest,
    ) -> Result<PermissionGroupRecord, XingshiFormalError> {
        validate_group_change_request(
            &request.actor_person_id,
            &request.group_id,
            &request.display_name,
            &request.soft_prompt_description,
            request.expected_group_revision,
            request.expected_governance_revision,
        )?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        require_expected_revision(current_revision, request.expected_governance_revision)?;
        let actor_group = require_person_permission(
            &mut transaction,
            &request.actor_person_id,
            HardPermission::GroupPolicyManage,
        )?;
        if actor_group == request.group_id {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        require_assignable_permissions(&request.hard_permissions)?;
        require_permission_subset(&mut transaction, &actor_group, &request.hard_permissions)?;
        let expected_group_revision =
            i64::try_from(request.expected_group_revision).map_err(|_| invalid_request())?;
        let values = permission_values(&request.hard_permissions);
        let row = transaction
            .query_opt(
                "UPDATE beichen_governance.permission_groups SET
                    display_name = $1, soft_prompt_description = $2,
                    group_revision = group_revision + 1,
                    group_policy_manage = $3, group_membership_assign = $4,
                    memory_privileged_maintain = $5, connector_manage = $6,
                    restricted_data_access = $7, automation_manage = $8,
                    workspace_write = $9, process_control = $10,
                    external_publish = $11, thread_cross_control = $12,
                    system_maintenance = $13, system_settings = $14
                 WHERE group_id = $15 AND group_revision = $16
                   AND group_id NOT IN ($17, $18)
                 RETURNING group_id, display_name, soft_prompt_description,
                    builtin_kind, group_revision, group_policy_manage,
                    group_membership_assign, memory_privileged_maintain,
                    connector_manage, restricted_data_access, automation_manage,
                    workspace_write, process_control, external_publish, thread_cross_control,
                    system_maintenance, system_settings",
                &[
                    &request.display_name.trim(),
                    &request.soft_prompt_description.trim(),
                    &values[0],
                    &values[1],
                    &values[2],
                    &values[3],
                    &values[4],
                    &values[5],
                    &values[6],
                    &values[7],
                    &values[8],
                    &values[9],
                    &values[10],
                    &values[11],
                    &request.group_id,
                    &expected_group_revision,
                    &CORE_ADMIN_GROUP_ID,
                    &STRANGER_GROUP_ID,
                ],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
        let next_revision = advance_governance_revision(&mut transaction, current_revision)?;
        transaction.commit().map_err(storage)?;
        let mut group = row_to_permission_group_without_governance(&row)?;
        group.governance_revision = positive_u64(next_revision)?;
        Ok(group)
    }

    pub fn delete_permission_group(
        &self,
        request: &DeletePermissionGroupRequest,
    ) -> Result<u64, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        validate_group_id(&request.group_id)?;
        if is_immutable_group(&request.group_id)
            || request.expected_group_revision == 0
            || request.expected_governance_revision == 0
        {
            return Err(invalid_request());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        require_expected_revision(current_revision, request.expected_governance_revision)?;
        let actor_group = require_person_permission(
            &mut transaction,
            &request.actor_person_id,
            HardPermission::GroupPolicyManage,
        )?;
        if actor_group == request.group_id {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        ensure_group_has_no_protected_member(&mut transaction, &request.group_id)?;
        transaction
            .execute(
                "UPDATE yichen_xingshi.relationship_records
                 SET permission_group_id = $1,
                     revision = GREATEST(
                        revision + 1, updated_at_unix_ms + 1,
                        (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                     ),
                     updated_at_unix_ms = GREATEST(
                        revision + 1, updated_at_unix_ms + 1,
                        (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                     )
                 WHERE permission_group_id = $2",
                &[&STRANGER_GROUP_ID, &request.group_id],
            )
            .map_err(storage)?;
        let expected_group_revision =
            i64::try_from(request.expected_group_revision).map_err(|_| invalid_request())?;
        let deleted = transaction
            .execute(
                "DELETE FROM beichen_governance.permission_groups
                 WHERE group_id = $1 AND group_revision = $2",
                &[&request.group_id, &expected_group_revision],
            )
            .map_err(storage)?;
        if deleted != 1 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let next_revision = advance_governance_revision(&mut transaction, current_revision)?;
        transaction.commit().map_err(storage)?;
        positive_u64(next_revision)
    }

    pub fn assign_person_group(
        &self,
        request: &AssignPersonGroupRequest,
    ) -> Result<u64, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        validate_person_id(&request.target_person_id)?;
        validate_identifier(&request.workspace_id, 160)?;
        validate_group_id(&request.target_group_id)?;
        if request.actor_person_id == request.target_person_id
            || request.target_group_id == CORE_ADMIN_GROUP_ID
            || request.expected_relationship_revision == 0
            || request.expected_governance_revision == 0
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        require_expected_revision(current_revision, request.expected_governance_revision)?;
        let actor_group = require_person_permission(
            &mut transaction,
            &request.actor_person_id,
            HardPermission::GroupMembershipAssign,
        )?;
        ensure_assignable_person(&mut transaction, &request.target_person_id)?;
        require_group_permission_subset(&mut transaction, &actor_group, &request.target_group_id)?;
        let expected_relationship_revision =
            i64::try_from(request.expected_relationship_revision).map_err(|_| invalid_request())?;
        let updated = transaction
            .query_opt(
                "UPDATE yichen_xingshi.relationship_records AS relationship
                 SET permission_group_id = $1,
                     revision = GREATEST(
                        revision + 1, updated_at_unix_ms + 1,
                        (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                     ),
                     updated_at_unix_ms = GREATEST(
                        revision + 1, updated_at_unix_ms + 1,
                        (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                     )
                 FROM yichen_xingshi.relationship_person_identity_registry AS identity
                 WHERE relationship.workspace_id = $2
                   AND relationship.person_id = $3
                   AND relationship.revision = $4
                   AND identity.workspace_id = relationship.workspace_id
                   AND identity.person_id = relationship.person_id
                   AND identity.lifecycle_status = 'active'
                 RETURNING relationship.revision",
                &[
                    &request.target_group_id,
                    &request.workspace_id,
                    &request.target_person_id,
                    &expected_relationship_revision,
                ],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
        advance_governance_revision(&mut transaction, current_revision)?;
        transaction.commit().map_err(storage)?;
        positive_u64(updated.get::<_, i64>("revision"))
    }

    pub fn get_external_core_admin(
        &self,
        person_id: &str,
    ) -> Result<Option<ExternalCoreAdminRecord>, XingshiFormalError> {
        validate_person_id(person_id)?;
        let mut rows = self
            .client()?
            .query(
                "SELECT core.identity_person_id, core.person_id, core.status, core.credential_state,
                        core.credential_record_id, core.credential_revision,
                        core.record_revision, state.revision AS governance_revision
                 FROM beichen_governance.external_core_admins AS core
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton AND core.person_id = $1
                 LIMIT 2",
                &[&person_id],
            )
            .map_err(storage)?;
        if rows.len() > 1 {
            return Err(integrity_error());
        }
        rows.pop().as_ref().map(row_to_external_core).transpose()
    }

    pub fn get_external_core_admin_by_identity(
        &self,
        identity_person_id: &str,
    ) -> Result<Option<ExternalCoreAdminRecord>, XingshiFormalError> {
        validate_identity_person_id(identity_person_id)?;
        let mut rows = self
            .client()?
            .query(
                "SELECT core.identity_person_id, core.person_id, core.status,
                        core.credential_state, core.credential_record_id,
                        core.credential_revision, core.record_revision,
                        state.revision AS governance_revision
                 FROM beichen_governance.external_core_admins AS core
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton AND core.identity_person_id = $1
                 LIMIT 2",
                &[&identity_person_id],
            )
            .map_err(storage)?;
        if rows.len() > 1 {
            return Err(integrity_error());
        }
        rows.pop().as_ref().map(row_to_external_core).transpose()
    }

    pub fn list_external_core_admins(
        &self,
    ) -> Result<Vec<ExternalCoreAdminRecord>, XingshiFormalError> {
        self.client()?
            .query(
                "SELECT core.identity_person_id, core.person_id, core.status, core.credential_state,
                        core.credential_record_id, core.credential_revision,
                        core.record_revision, state.revision AS governance_revision
                 FROM beichen_governance.external_core_admins AS core
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton
                 ORDER BY core.person_id",
                &[],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_external_core)
            .collect()
    }

    /// Read public credential owners after prior governance transactions settle.
    /// Callers must also hold their original local credential lifecycle lease.
    pub fn credential_retirement_snapshot(
        &self,
        expected_database_name: &str,
    ) -> Result<Vec<ExternalCoreAdminRecord>, XingshiFormalError> {
        if expected_database_name.is_empty() {
            return Err(invalid_request());
        }
        let mut client = self.try_client()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .start()
            .map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL lock_timeout='500ms'; SET LOCAL statement_timeout='2s'")
            .map_err(storage)?;
        let database_name: String = transaction
            .query_one("SELECT current_database()::text AS database_name", &[])
            .map_err(storage)?
            .get("database_name");
        if database_name != expected_database_name {
            return Err(integrity_error());
        }
        lock_governance_revision(&mut transaction)?;
        // This separate statement gets a fresh READ COMMITTED snapshot after any lock wait.
        let records = transaction
            .query(
                "SELECT core.identity_person_id, core.person_id, core.status, core.credential_state,
                        core.credential_record_id, core.credential_revision,
                        core.record_revision, state.revision AS governance_revision
                 FROM beichen_governance.external_core_admins AS core
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton
                 ORDER BY core.person_id",
                &[],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_external_core)
            .collect::<Result<Vec<_>, _>>()?;
        transaction.commit().map_err(storage)?;
        Ok(records)
    }

    pub fn external_core_admins_page(
        &self,
        limit: u32,
        offset: u64,
    ) -> Result<GovernanceSettingsPage<ExternalCoreAdminRecord>, XingshiFormalError> {
        let (limit_i64, offset_i64) = governance_settings_page_bounds(limit, offset)?;
        let mut client = self.client()?;
        let total = count_governance_rows(
            &mut *client,
            "SELECT count(*) FROM beichen_governance.external_core_admins",
        )?;
        require_page_offset(total, offset)?;
        let records = client
            .query(
                "SELECT core.identity_person_id, core.person_id, core.status,
                        core.credential_state, core.credential_record_id,
                        core.credential_revision, core.record_revision,
                        state.revision AS governance_revision
                 FROM beichen_governance.external_core_admins AS core
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton
                 ORDER BY core.person_id
                 LIMIT $1 OFFSET $2",
                &[&limit_i64, &offset_i64],
            )
            .map_err(storage)?
            .iter()
            .map(row_to_external_core)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(GovernanceSettingsPage {
            records,
            total,
            offset,
            limit,
        })
    }

    pub fn upsert_external_core_admin(
        &self,
        request: &UpsertExternalCoreAdminRequest,
    ) -> Result<ExternalCoreAdminRecord, XingshiFormalError> {
        validate_identity_person_id(&request.identity_person_id)?;
        validate_person_id(&request.person_id)?;
        crate::self_identity::require_ordinary_person(&request.person_id)?;
        validate_credential_record_id(&request.credential_record_id)?;
        if request.credential_revision == 0 || request.expected_governance_revision == 0 {
            return Err(invalid_request());
        }
        let expected_governance_revision =
            i64::try_from(request.expected_governance_revision).map_err(|_| invalid_request())?;
        let credential_revision =
            i64::try_from(request.credential_revision).map_err(|_| invalid_request())?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = transaction
            .query_opt(
                "SELECT revision FROM beichen_governance.governance_state
                 WHERE singleton FOR UPDATE",
                &[],
            )
            .map_err(storage)?
            .ok_or_else(integrity_error)?
            .get::<_, i64>("revision");
        if current_revision != expected_governance_revision {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let person_exists = transaction
            .query_opt(
                "SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                 JOIN yichen_xingshi.relationship_person_identity_registry AS identity
                   ON identity.workspace_id = relationship.workspace_id
                  AND identity.person_id = relationship.person_id
                  AND identity.lifecycle_status = 'active'
                 WHERE relationship.person_id = $1 LIMIT 2",
                &[&request.person_id],
            )
            .map_err(storage)?
            .is_some();
        if !person_exists {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound));
        }
        let existing = transaction
            .query_opt(
                "SELECT identity_person_id, status, credential_state, credential_record_id,
                        credential_revision, record_revision
                 FROM beichen_governance.external_core_admins
                 WHERE person_id = $1 FOR UPDATE",
                &[&request.person_id],
            )
            .map_err(storage)?;
        let existing = existing
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
        if existing
            .get::<_, Option<String>>("identity_person_id")
            .as_deref()
            != Some(request.identity_person_id.as_str())
            || existing.get::<_, String>("status") != request.status.as_str()
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let unchanged = {
            existing
                .get::<_, Option<String>>("identity_person_id")
                .as_deref()
                == Some(request.identity_person_id.as_str())
                && existing.get::<_, String>("status") == request.status.as_str()
                && existing.get::<_, String>("credential_state")
                    == request.credential_state.as_str()
                && existing.get::<_, String>("credential_record_id") == request.credential_record_id
                && existing.get::<_, i64>("credential_revision") == credential_revision
        };
        let advances_governance = !unchanged && request.status == ExternalCoreAdminStatus::Active;
        let next_governance_revision = if !advances_governance {
            current_revision
        } else {
            current_revision
                .checked_add(1)
                .ok_or_else(integrity_error)?
        };
        let row = if unchanged {
            transaction
                .query_one(
                    "SELECT identity_person_id, person_id, status, credential_state,
                            credential_record_id, credential_revision, record_revision
                     FROM beichen_governance.external_core_admins WHERE person_id = $1",
                    &[&request.person_id],
                )
                .map_err(storage)?
        } else {
            transaction
                .query_one(
                    "UPDATE beichen_governance.external_core_admins SET
                        credential_state = $1,
                        credential_record_id = $2,
                        credential_revision = $3,
                        record_revision = record_revision + 1,
                        updated_at = now()
                     WHERE person_id = $4 AND identity_person_id = $5 AND status = $6
                     RETURNING identity_person_id, person_id, status, credential_state,
                               credential_record_id, credential_revision, record_revision",
                    &[
                        &request.credential_state.as_str(),
                        &request.credential_record_id,
                        &credential_revision,
                        &request.person_id,
                        &request.identity_person_id,
                        &request.status.as_str(),
                    ],
                )
                .map_err(storage)?
        };
        if advances_governance {
            let updated = transaction
                .execute(
                    "UPDATE beichen_governance.governance_state
                     SET revision = $1, updated_at = now()
                     WHERE singleton AND revision = $2",
                    &[&next_governance_revision, &current_revision],
                )
                .map_err(storage)?;
            if updated != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
        transaction.commit().map_err(storage)?;
        let mut record = row_to_external_core_without_governance(&row)?;
        record.governance_revision = positive_u64(next_governance_revision)?;
        Ok(record)
    }

    pub fn bind_installation_root_and_bootstrap(
        &self,
        request: &BootstrapInstallationRootRequest,
    ) -> Result<InstallationRootBinding, XingshiFormalError> {
        validate_identity_person_id(&request.yichen_identity_id)?;
        validate_identifier(&request.workspace_id, 160)?;
        validate_person_id(&request.person_id)?;
        crate::self_identity::require_ordinary_person(&request.person_id)?;
        validate_group_text(&request.account_name, 256, false)?;
        validate_group_text(&request.display_name, 256, false)?;
        validate_credential_record_id(&request.credential_record_id)?;
        if request.credential_revision == 0 || request.expected_governance_revision == 0 {
            return Err(invalid_request());
        }
        let credential_revision =
            i64::try_from(request.credential_revision).map_err(|_| invalid_request())?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        if let Some(existing) = transaction
            .query_opt(
                "SELECT yichen_identity_id, workspace_id, person_id
                 FROM beichen_governance.installation_root_binding
                 WHERE singleton FOR SHARE",
                &[],
            )
            .map_err(storage)?
        {
            if existing.get::<_, String>("yichen_identity_id") == request.yichen_identity_id
                && existing.get::<_, String>("workspace_id") == request.workspace_id
                && existing.get::<_, String>("person_id") == request.person_id
            {
                // Re-running authenticated bootstrap also completes any fields
                // added to the root relationship contract after installation.
                // The enclosing transaction rolls this back unless the full
                // root binding and credential invariant still holds.
                ensure_bootstrap_relationship(&mut transaction, request)?;
                if bootstrap_binding_is_complete(&mut transaction, request)? {
                    transaction.commit().map_err(storage)?;
                    return Ok(InstallationRootBinding {
                        yichen_identity_id: request.yichen_identity_id.clone(),
                        workspace_id: request.workspace_id.clone(),
                        person_id: request.person_id.clone(),
                        governance_revision: positive_u64(current_revision)?,
                    });
                }
            }
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        require_expected_revision(current_revision, request.expected_governance_revision)?;
        let existing_core_count = transaction
            .query_one(
                "SELECT count(*)::bigint AS count
                 FROM beichen_governance.external_core_admins",
                &[],
            )
            .map_err(storage)?
            .get::<_, i64>("count");
        if existing_core_count != 0 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        ensure_bootstrap_relationship(&mut transaction, request)?;
        transaction
            .execute(
                "INSERT INTO beichen_governance.installation_root_binding (
                    singleton, yichen_identity_id, workspace_id, person_id, bound_at
                 ) VALUES (true, $1, $2, $3, now())",
                &[
                    &request.yichen_identity_id,
                    &request.workspace_id,
                    &request.person_id,
                ],
            )
            .map_err(storage)?;
        transaction
            .execute(
                "INSERT INTO beichen_governance.external_core_admins (
                    identity_person_id, person_id, status, credential_state,
                    credential_record_id, credential_revision, record_revision,
                    created_at, updated_at
                 ) VALUES ($1, $2, 'active', 'ready', $3, $4, 1, now(), now())",
                &[
                    &request.yichen_identity_id,
                    &request.person_id,
                    &request.credential_record_id,
                    &credential_revision,
                ],
            )
            .map_err(storage)?;
        let next_revision = advance_governance_revision(&mut transaction, current_revision)?;
        transaction.commit().map_err(storage)?;
        Ok(InstallationRootBinding {
            yichen_identity_id: request.yichen_identity_id.clone(),
            workspace_id: request.workspace_id.clone(),
            person_id: request.person_id.clone(),
            governance_revision: positive_u64(next_revision)?,
        })
    }

    pub fn bind_native_principal(
        &self,
        request: &BindNativePrincipalRequest,
    ) -> Result<NativePrincipalBindingReceipt, XingshiFormalError> {
        self.bind_native_principal_with_lock(request, false)
    }

    pub fn try_bind_native_principal(
        &self,
        request: &BindNativePrincipalRequest,
    ) -> Result<NativePrincipalBindingReceipt, XingshiFormalError> {
        self.bind_native_principal_with_lock(request, true)
    }

    fn bind_native_principal_with_lock(
        &self,
        request: &BindNativePrincipalRequest,
        bounded: bool,
    ) -> Result<NativePrincipalBindingReceipt, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        validate_identifier(&request.workspace_id, 160)?;
        validate_person_id(&request.target_person_id)?;
        crate::self_identity::require_ordinary_person(&request.target_person_id)?;
        validate_identity_person_id(&request.native_principal_id)?;
        if request.actor_person_id != request.target_person_id
            || request.expected_relationship_revision == 0
            || request.expected_governance_revision == 0
        {
            return Err(invalid_request());
        }
        let account_key = runtime_identity_account_key(
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            &request.native_principal_id,
        )?;
        let mut client = if bounded {
            self.try_client()?
        } else {
            self.client()?
        };
        let mut transaction = client.transaction().map_err(storage)?;
        if bounded {
            transaction
                .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
                .map_err(storage)?;
        }
        let current_governance_revision = lock_governance_revision(&mut transaction)?;
        require_expected_revision(
            current_governance_revision,
            request.expected_governance_revision,
        )?;
        require_active_core_person(
            &mut transaction,
            &request.workspace_id,
            &request.actor_person_id,
        )?;
        let current = transaction
            .query_opt(
                "SELECT relationship.revision,
                        relationship.channel_identity_index_json ->> $3 AS account_value
                 FROM yichen_xingshi.relationship_records AS relationship
                 JOIN yichen_xingshi.relationship_person_identity_registry AS identity
                   ON identity.workspace_id = relationship.workspace_id
                  AND identity.person_id = relationship.person_id
                  AND identity.lifecycle_status = 'active'
                 WHERE relationship.workspace_id = $1 AND relationship.person_id = $2
                 FOR UPDATE OF relationship",
                &[
                    &request.workspace_id,
                    &request.target_person_id,
                    &account_key,
                ],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let relationship_revision = positive_u64(current.get::<_, i64>("revision"))?;
        if relationship_revision != request.expected_relationship_revision {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if let Some(value) = current.get::<_, Option<String>>("account_value") {
            if value != request.native_principal_id {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            ensure_account_binding_matches(
                &mut transaction,
                &request.workspace_id,
                &account_key,
                &request.native_principal_id,
                &request.target_person_id,
            )?;
            let relationship_revision = synchronize_channel_details(
                &mut transaction,
                &request.workspace_id,
                &request.target_person_id,
                Some((
                    YICHEN_NATIVE_INGRESS_DOMAIN,
                    BEICHEN_NATIVE_STABLE_ENDPOINT,
                    &request.native_principal_id,
                )),
                true,
            )?;
            transaction.commit().map_err(storage)?;
            return Ok(NativePrincipalBindingReceipt {
                person_id: request.target_person_id.clone(),
                account_key,
                relationship_revision: positive_u64(relationship_revision)?,
                governance_revision: positive_u64(current_governance_revision)?,
            });
        }
        ensure_account_key_is_unbound(&mut transaction, &request.workspace_id, &account_key)?;
        let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
        let source_ref = native_binding_source_ref(
            &request.workspace_id,
            &request.target_person_id,
            &request.native_principal_id,
            &request.actor_person_id,
        );
        let expected_relationship_revision =
            i64::try_from(relationship_revision).map_err(|_| integrity_error())?;
        let updated_revision = transaction
            .query_opt(
                "UPDATE yichen_xingshi.relationship_records SET
                    channel_identity_index_json = channel_identity_index_json
                        || jsonb_build_object($4::text, $5::text),
                    source_refs_json = source_refs_json || jsonb_build_array($6::text),
                    revision = GREATEST(revision + 1, updated_at_unix_ms + 1, $7),
                    updated_at_unix_ms = GREATEST(
                        revision + 1, updated_at_unix_ms + 1, $7
                    )
                 WHERE workspace_id = $1 AND person_id = $2 AND revision = $3
                 RETURNING revision",
                &[
                    &request.workspace_id,
                    &request.target_person_id,
                    &expected_relationship_revision,
                    &account_key,
                    &request.native_principal_id,
                    &source_ref,
                    &now,
                ],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?
            .get::<_, i64>("revision");
        insert_account_binding(
            &mut transaction,
            &request.workspace_id,
            &account_key,
            &request.native_principal_id,
            &request.target_person_id,
            now,
        )?;
        synchronize_channel_details(
            &mut transaction,
            &request.workspace_id,
            &request.target_person_id,
            Some((
                YICHEN_NATIVE_INGRESS_DOMAIN,
                BEICHEN_NATIVE_STABLE_ENDPOINT,
                &request.native_principal_id,
            )),
            false,
        )?;
        let next_governance_revision =
            advance_governance_revision(&mut transaction, current_governance_revision)?;
        transaction.commit().map_err(storage)?;
        Ok(NativePrincipalBindingReceipt {
            person_id: request.target_person_id.clone(),
            account_key,
            relationship_revision: positive_u64(updated_revision)?,
            governance_revision: positive_u64(next_governance_revision)?,
        })
    }

    pub fn bind_verified_personal_channel_aliases<G>(
        &self,
        request: &BindVerifiedPersonalChannelAliasesRequest,
        enter_admission: impl FnOnce() -> Result<G, ()>,
    ) -> Result<NativePrincipalBindingReceipt, XingshiFormalError> {
        validate_identifier(&request.workspace_id, 160)?;
        validate_person_id(&request.person_id)?;
        crate::self_identity::require_ordinary_person(&request.person_id)?;
        validate_identity_person_id(&request.host_native_principal_id)?;
        validate_identity_person_id(&request.event_native_principal_id)?;
        validate_identifier(&request.event_id, 256)?;
        if request.framework_workspace_id.len() != 32
            || !request.framework_workspace_id.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            || request.expected_relationship_revision == 0
            || request.expected_governance_revision == 0
        { return Err(invalid_request()); }
        let endpoint = format!("yichen_framework:{}", request.framework_workspace_id);
        let native_host_key = runtime_identity_account_key(
            YICHEN_NATIVE_INGRESS_DOMAIN, BEICHEN_NATIVE_STABLE_ENDPOINT, &request.host_native_principal_id,
        )?;
        let mut client = self.try_client()?;
        let mut tx = client.transaction().map_err(storage)?;
        tx.batch_execute("SET LOCAL transaction_timeout='5s'; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'").map_err(storage)?;
        let _admission = enter_admission()
            .map_err(|()| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
        let governance_revision = lock_governance_revision(&mut tx)?;
        require_expected_revision(governance_revision, request.expected_governance_revision)?;
        require_active_core_person(&mut tx, &request.workspace_id, &request.person_id)?;
        if tx.query_opt("SELECT 1 FROM beichen_governance.installation_root_binding
            WHERE singleton AND workspace_id=$1 AND person_id=$2 FOR SHARE",
            &[&request.workspace_id, &request.person_id]).map_err(storage)?.is_none()
        { return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition)); }
        let row = tx.query_opt("SELECT revision,channel_identity_index_json,channel_identities_json
            FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2 FOR UPDATE",
            &[&request.workspace_id, &request.person_id]).map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let revision: i64 = row.get(0);
        require_expected_revision(revision, request.expected_relationship_revision)?;
        let mut index: BTreeMap<String,String> = serde_json::from_value(row.get(1)).map_err(|_|integrity_error())?;
        if index.get(&native_host_key) != Some(&request.host_native_principal_id) {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition));
        }
        ensure_account_binding_matches(&mut tx, &request.workspace_id, &native_host_key,
            &request.host_native_principal_id, &request.person_id)?;
        let original = index.clone();
        let mut bindings = BTreeMap::new();
        for principal in [&request.host_native_principal_id, &request.event_native_principal_id] {
            for (domain, stable_endpoint) in [
                (YICHEN_NATIVE_INGRESS_DOMAIN, BEICHEN_NATIVE_STABLE_ENDPOINT),
                ("external_channel", endpoint.as_str()),
            ] {
                let key = runtime_identity_account_key(domain, stable_endpoint, principal)?;
                if let Some(value) = index.get(&key) {
                    if value != principal { return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict)); }
                    ensure_account_binding_matches(&mut tx, &request.workspace_id, &key, principal, &request.person_id)?;
                } else {
                    ensure_account_key_is_unbound(&mut tx, &request.workspace_id, &key)?;
                    index.insert(key.clone(), principal.clone());
                }
                bindings.insert(key, principal.clone());
            }
        }
        let stored: crate::ChannelIdentities = serde_json::from_value(row.get(2)).map_err(|_|integrity_error())?;
        let details = crate::channel_identities::hydrate_channel_identities(stored.clone(), &index);
        crate::channel_identities::validate_channel_identities(&details, &index)?;
        let now = i64::try_from(unix_time_ms()?).map_err(|_|integrity_error())?;
        let changed = index != original || details != stored;
        let mut next_revision = revision;
        if changed {
            let source_ref = format!("authenticated_personal_event_aliases:{}", sha256_fields(&[
                &request.workspace_id, &request.person_id, &request.framework_workspace_id,
                &request.host_native_principal_id, &request.event_native_principal_id, &request.event_id,
            ]));
            let index_json = serde_json::to_string(&index).map_err(|_|integrity_error())?;
            let details_json = serde_json::to_string(&details).map_err(|_|integrity_error())?;
            next_revision = tx.query_opt("UPDATE yichen_xingshi.relationship_records SET
                channel_identity_index_json=($4::text)::jsonb, channel_identities_json=($5::text)::jsonb,
                source_refs_json=CASE WHEN source_refs_json ? $6::text THEN source_refs_json ELSE source_refs_json || jsonb_build_array($6::text) END,
                revision=GREATEST(revision+1,updated_at_unix_ms+1,$7), updated_at_unix_ms=GREATEST(revision+1,updated_at_unix_ms+1,$7)
                WHERE workspace_id=$1 AND person_id=$2 AND revision=$3 RETURNING revision",
                &[&request.workspace_id, &request.person_id, &revision, &index_json, &details_json, &source_ref, &now])
                .map_err(storage)?.ok_or_else(||XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?.get(0);
        }
        for (key, principal) in bindings {
            insert_account_binding(&mut tx, &request.workspace_id, &key, &principal, &request.person_id, now)?;
        }
        let next_governance = if changed { advance_governance_revision(&mut tx, governance_revision)? } else { governance_revision };
        tx.commit().map_err(storage)?;
        Ok(NativePrincipalBindingReceipt {
            person_id: request.person_id.clone(),
            account_key: runtime_identity_account_key("external_channel", &endpoint, &request.event_native_principal_id)?,
            relationship_revision: positive_u64(next_revision)?, governance_revision: positive_u64(next_governance)?,
        })
    }

    pub fn bind_verified_channel_account(
        &self,
        request: &BindVerifiedChannelAccountRequest,
    ) -> Result<NativePrincipalBindingReceipt, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        validate_person_id(&request.target_person_id)?;
        crate::self_identity::require_ordinary_person(&request.target_person_id)?;
        validate_identifier(&request.workspace_id, 160)?;
        let endpoint_workspace = request.stable_endpoint.strip_prefix("yichen_framework:");
        if request.actor_person_id != request.target_person_id
            || request.ingress_domain != "external_channel"
            || endpoint_workspace.is_none_or(|value| {
                value.len() != 32
                    || !value
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            })
            || !matches!(request.account_id.len(), 32 | 64)
            || !request
                .account_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            || request.expected_relationship_revision == 0
            || request.expected_governance_revision == 0
        {
            return Err(invalid_request());
        }
        crate::channel_identities::validate_reference_values(
            &request.nicknames,
            &request.attributes,
        )?;
        let account_key = runtime_identity_account_key(
            &request.ingress_domain,
            &request.stable_endpoint,
            &request.account_id,
        )?;
        let mut client = self.try_client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout = '2s'; SET LOCAL lock_timeout = '100ms'")
            .map_err(storage)?;
        let governance_revision = lock_governance_revision(&mut transaction)?;
        require_expected_revision(governance_revision, request.expected_governance_revision)?;
        require_active_core_person(
            &mut transaction,
            &request.workspace_id,
            &request.actor_person_id,
        )?;
        if request.account_id.len() == 64 {
            let native_key = runtime_identity_account_key(
                YICHEN_NATIVE_INGRESS_DOMAIN,
                BEICHEN_NATIVE_STABLE_ENDPOINT,
                &request.account_id,
            )?;
            let verified_native = transaction.query_opt(
                "SELECT 1 FROM yichen_xingshi.relationship_account_bindings AS binding
                 JOIN yichen_xingshi.relationship_records AS relationship
                   ON relationship.workspace_id=binding.workspace_id AND relationship.person_id=binding.person_id
                  AND relationship.record_id=binding.record_id
                 WHERE binding.workspace_id=$1 AND binding.person_id=$2 AND binding.account_key=$3
                   AND binding.account_value=$4 AND relationship.channel_identity_index_json ->> $3=$4",
                &[&request.workspace_id, &request.target_person_id, &native_key, &request.account_id],
            ).map_err(storage)?.is_some();
            if !verified_native {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        let row = transaction
            .query_opt(
                "SELECT relationship.revision, relationship.channel_identity_index_json,
                    relationship.channel_identities_json
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id=relationship.workspace_id
              AND identity.person_id=relationship.person_id AND identity.lifecycle_status='active'
             WHERE relationship.workspace_id=$1 AND relationship.person_id=$2
             FOR UPDATE OF relationship",
                &[&request.workspace_id, &request.target_person_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let revision = row.get::<_, i64>("revision");
        require_expected_revision(revision, request.expected_relationship_revision)?;
        let mut index: BTreeMap<String, String> =
            serde_json::from_value(row.get("channel_identity_index_json"))
                .map_err(|_| integrity_error())?;
        let already_bound = index.get(&account_key).is_some();
        if let Some(value) = index.get(&account_key) {
            if value != &request.account_id {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            ensure_account_binding_matches(
                &mut transaction,
                &request.workspace_id,
                &account_key,
                &request.account_id,
                &request.target_person_id,
            )?;
        } else {
            ensure_account_key_is_unbound(&mut transaction, &request.workspace_id, &account_key)?;
            index.insert(account_key.clone(), request.account_id.clone());
        }
        let stored: crate::ChannelIdentities =
            serde_json::from_value(row.get("channel_identities_json"))
                .map_err(|_| integrity_error())?;
        let mut details =
            crate::channel_identities::hydrate_channel_identities(stored.clone(), &index);
        crate::channel_identities::upsert_channel_identity(
            &mut details,
            &request.ingress_domain,
            &request.stable_endpoint,
            &request.account_id,
            &request.nicknames,
            &request.attributes,
        )?;
        crate::channel_identities::validate_channel_identities(&details, &index)?;
        let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
        let mut updated_revision = revision;
        if !already_bound || details != stored {
            let index_json = serde_json::to_string(&index).map_err(|_| integrity_error())?;
            let details_json = serde_json::to_string(&details).map_err(|_| integrity_error())?;
            let source_ref = format!(
                "authenticated_server_owner_binding:{}",
                sha256_fields(&[
                    &request.workspace_id,
                    &request.target_person_id,
                    &account_key
                ])
            );
            updated_revision = transaction.query_opt(
                "UPDATE yichen_xingshi.relationship_records SET
                    channel_identity_index_json=($4::text)::jsonb,
                    channel_identities_json=($5::text)::jsonb,
                    source_refs_json=CASE WHEN source_refs_json ? $6::text THEN source_refs_json ELSE source_refs_json || jsonb_build_array($6::text) END,
                    revision=GREATEST(revision+1,updated_at_unix_ms+1,$7),
                    updated_at_unix_ms=GREATEST(revision+1,updated_at_unix_ms+1,$7)
                 WHERE workspace_id=$1 AND person_id=$2 AND revision=$3 RETURNING revision",
                &[&request.workspace_id, &request.target_person_id, &revision, &index_json, &details_json, &source_ref, &now],
            ).map_err(storage)?.ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?.get("revision");
        }
        insert_account_binding(
            &mut transaction,
            &request.workspace_id,
            &account_key,
            &request.account_id,
            &request.target_person_id,
            now,
        )?;
        let next_governance_revision = if already_bound {
            governance_revision
        } else {
            advance_governance_revision(&mut transaction, governance_revision)?
        };
        transaction.commit().map_err(storage)?;
        Ok(NativePrincipalBindingReceipt {
            person_id: request.target_person_id.clone(),
            account_key,
            relationship_revision: positive_u64(updated_revision)?,
            governance_revision: positive_u64(next_governance_revision)?,
        })
    }

    pub fn native_principal_binding_target(
        &self,
        workspace_id: &str,
        actor_person_id: &str,
    ) -> Result<NativePrincipalBindingTarget, XingshiFormalError> {
        validate_identifier(workspace_id, 160)?;
        validate_person_id(actor_person_id)?;
        let mut client = self.client()?;
        load_native_principal_binding_target(&mut *client, workspace_id, actor_person_id)
    }

    pub fn try_native_principal_binding_target(
        &self,
        workspace_id: &str,
        actor_person_id: &str,
    ) -> Result<NativePrincipalBindingTarget, XingshiFormalError> {
        validate_identifier(workspace_id, 160)?;
        validate_person_id(actor_person_id)?;
        let mut client = self.try_client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
            .map_err(storage)?;
        let result =
            load_native_principal_binding_target(&mut transaction, workspace_id, actor_person_id)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    /// Bounded, strictly read-only access to the already-bound installation
    /// person. This does not authenticate the request or grant a native role.
    /// External-channel callers must supply their original exact account so a
    /// conflicting existing association is checked in the same snapshot.
    pub fn try_read_current_installation_person(
        &self,
        request: &ReadCurrentInstallationPersonRequest,
    ) -> Result<CurrentInstallationPersonRead, XingshiFormalError> {
        let exact_keys = validate_read_current_installation_person_request(request)?;
        let native_account_key = runtime_identity_account_key(
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            &request.host_native_principal_id,
        )?;
        let mut client = self.try_client()?;
        let mut transaction = client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
            .map_err(storage)?;
        let mut rows = transaction
            .query(
                &format!(
                    "SELECT root.yichen_identity_id, root.workspace_id AS root_workspace_id,
                            root.person_id AS root_person_id,
                            relationship.record_id, relationship.person_id,
                            relationship.objective_identity_attributes_json,
                            relationship.channel_identity_index_json,
                            relationship.channel_identities_json,
                            relationship.objective_relationships_json,
                            relationship.subjective_relationships_json,
                            relationship.subjective_affinity,
                            relationship.knowledge_and_experiences_json,
                            relationship.long_term_summary, relationship.temporary_notes,
                            relationship.person_relationships_json,
                            relationship.permission_group_id, relationship.occurred_week,
                            relationship.revision,
                            binding.account_key AS native_account_key,
                            binding.account_value AS native_account_value,
                            binding.record_id AS native_record_id,
                            binding.person_id AS native_person_id,
                            core.identity_person_id AS core_identity_person_id,
                            core.record_revision AS core_record_revision,
                            core.credential_revision AS core_credential_revision,
                            {GROUP_SELECT_COLUMNS}, state.revision AS governance_revision
                     FROM beichen_governance.installation_root_binding AS root
                     JOIN yichen_xingshi.relationship_records AS relationship
                       ON relationship.workspace_id = root.workspace_id
                      AND relationship.person_id = root.person_id
                     JOIN yichen_xingshi.relationship_account_bindings AS binding
                       ON binding.workspace_id = relationship.workspace_id
                      AND binding.record_id = relationship.record_id
                      AND binding.person_id = relationship.person_id
                      AND binding.account_key = $1
                     JOIN beichen_governance.external_core_admins AS core
                       ON core.person_id = root.person_id
                     JOIN beichen_governance.permission_groups AS groups
                       ON groups.group_id = relationship.permission_group_id
                     CROSS JOIN beichen_governance.governance_state AS state
                     WHERE root.singleton AND state.singleton
                     LIMIT 2"
                ),
                &[&native_account_key],
            )
            .map_err(storage)?;
        if rows.len() != 1 {
            return Err(if rows.is_empty() {
                XingshiFormalError::new(XingshiFormalErrorKind::NotFound)
            } else {
                integrity_error()
            });
        }
        let row = rows.pop().ok_or_else(integrity_error)?;
        let root = InstallationRootBinding {
            yichen_identity_id: row.get("yichen_identity_id"),
            workspace_id: row.get("root_workspace_id"),
            person_id: row.get("root_person_id"),
            governance_revision: positive_u64(row.get("governance_revision"))?,
        };
        let profile = row_to_runtime_relationship(row.clone())?;
        let group = row_to_permission_group(&row)?;
        // Reuse the original active person-registry and active/ready core check
        // under this transaction, not the unqualified profile-by-PID read.
        let active_target = load_native_principal_binding_target(
            &mut transaction,
            &root.workspace_id,
            &root.person_id,
        )?;
        let snapshot = CurrentInstallationPersonSnapshot {
            read: CurrentInstallationPersonRead {
                root,
                profile,
                group: GovernanceGroupProjection {
                    group_id: group.group_id,
                    group_name: group.display_name,
                    soft_prompt_description: group.soft_prompt_description,
                    group_revision: group.group_revision,
                    governance_revision: group.governance_revision,
                },
            },
            active_target,
            native_account_key: row.get("native_account_key"),
            native_account_value: row.get("native_account_value"),
            native_record_id: row.get("native_record_id"),
            native_person_id: row.get("native_person_id"),
            core_identity_person_id: row.get("core_identity_person_id"),
            core_record_revision: row.get("core_record_revision"),
            core_credential_revision: row.get("core_credential_revision"),
        };
        validate_current_installation_person_snapshot(request, &snapshot)?;
        if let Some(exact) = &request.exact_channel {
            let lookup = PostgresXingshiFormalStore::lookup_runtime_identity_with_client(
                &mut transaction,
                exact,
                exact_keys.ok_or_else(integrity_error)?,
            )?;
            validate_current_installation_person_exact_lookup(&snapshot.read.profile, &lookup)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(snapshot.read)
    }
}

fn validate_read_current_installation_person_request(
    request: &ReadCurrentInstallationPersonRequest,
) -> Result<Option<BTreeMap<String, String>>, XingshiFormalError> {
    validate_identifier(&request.workspace_id, 160)?;
    validate_identity_person_id(&request.host_native_principal_id)?;
    request
        .exact_channel
        .as_ref()
        .map(|exact| {
            if exact.workspace_id != request.workspace_id {
                return Err(invalid_request());
            }
            PostgresXingshiFormalStore::runtime_identity_request_account_keys(exact)
        })
        .transpose()
}

fn validate_current_installation_person_snapshot(
    request: &ReadCurrentInstallationPersonRequest,
    snapshot: &CurrentInstallationPersonSnapshot,
) -> Result<(), XingshiFormalError> {
    let CurrentInstallationPersonRead { root, profile, group } = &snapshot.read;
    validate_identity_person_id(&root.yichen_identity_id).map_err(|_| integrity_error())?;
    validate_identifier(&root.workspace_id, 160).map_err(|_| integrity_error())?;
    validate_person_id(&root.person_id).map_err(|_| integrity_error())?;
    validate_identifier(&profile.record_id, 160).map_err(|_| integrity_error())?;
    validate_group_id(&group.group_id).map_err(|_| integrity_error())?;
    positive_u64(snapshot.core_record_revision)?;
    positive_u64(snapshot.core_credential_revision)?;
    if root.workspace_id != request.workspace_id {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    if root.person_id != profile.person_id
        || snapshot.core_identity_person_id != root.yichen_identity_id
        || group.group_id != profile.permission_group_id
        || snapshot.active_target.person_id != root.person_id
        || snapshot.active_target.relationship_revision != profile.revision
        || snapshot.active_target.governance_revision != root.governance_revision
        || group.governance_revision != root.governance_revision
        || root.governance_revision == 0
        || profile.revision == 0
        || group.group_revision == 0
    {
        return Err(integrity_error());
    }
    let native_account_key = runtime_identity_account_key(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        &request.host_native_principal_id,
    )?;
    if snapshot.native_account_key != native_account_key
        || snapshot.native_account_value != request.host_native_principal_id
        || snapshot.native_record_id != profile.record_id
        || snapshot.native_person_id != root.person_id
        || profile.channel_identity_index.get(&native_account_key)
            != Some(&request.host_native_principal_id)
    {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    Ok(())
}

fn validate_current_installation_person_exact_lookup(
    profile: &RuntimeRelationshipHit,
    lookup: &RuntimeIdentityLookup,
) -> Result<(), XingshiFormalError> {
    match lookup {
        RuntimeIdentityLookup::Unresolved => Ok(()),
        RuntimeIdentityLookup::Conflict { .. } => {
            Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
        }
        RuntimeIdentityLookup::Resolved(exact) => {
            if exact.person_id != profile.person_id || exact.record_id != profile.record_id {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            if exact.permission_group_id != profile.permission_group_id
                || exact.revision != profile.revision
                || exact.person_profile.as_ref() != Some(profile)
            {
                return Err(integrity_error());
            }
            Ok(())
        }
    }
}

fn load_native_principal_binding_target(
    client: &mut impl postgres::GenericClient,
    workspace_id: &str,
    actor_person_id: &str,
) -> Result<NativePrincipalBindingTarget, XingshiFormalError> {
    let mut rows = client
        .query(
            "SELECT relationship.person_id, relationship.revision,
                        state.revision AS governance_revision
                 FROM yichen_xingshi.relationship_records AS relationship
                 JOIN yichen_xingshi.relationship_person_identity_registry AS identity
                   ON identity.workspace_id = relationship.workspace_id
                  AND identity.person_id = relationship.person_id
                  AND identity.lifecycle_status = 'active'
                 JOIN beichen_governance.external_core_admins AS core
                   ON core.person_id = relationship.person_id
                  AND core.status = 'active'
                  AND core.credential_state = 'ready'
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE state.singleton
                   AND relationship.workspace_id = $1
                   AND relationship.person_id = $2
                 LIMIT 2",
            &[&workspace_id, &actor_person_id],
        )
        .map_err(storage)?;
    if rows.len() != 1 {
        return Err(if rows.is_empty() {
            XingshiFormalError::new(XingshiFormalErrorKind::NotFound)
        } else {
            integrity_error()
        });
    }
    let row = rows.pop().ok_or_else(integrity_error)?;
    Ok(NativePrincipalBindingTarget {
        person_id: row.get("person_id"),
        relationship_revision: positive_u64(row.get::<_, i64>("revision"))?,
        governance_revision: positive_u64(row.get::<_, i64>("governance_revision"))?,
    })
}

impl PostgresGovernanceStore {
    pub fn manage_own_channel_identities(
        &self,
        request: &ManageOwnChannelIdentitiesRequest,
    ) -> Result<ManageOwnChannelIdentitiesReceipt, XingshiFormalError> {
        validate_person_id(&request.actor_person_id)?;
        crate::self_identity::require_ordinary_person(&request.actor_person_id)?;
        validate_identifier(&request.audit_nonce, 256)?;
        validate_qq_identity_manage_request(request)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_governance_revision = lock_governance_revision(&mut transaction)?;
        let mut actor_rows = transaction
            .query(
                "SELECT relationship.workspace_id, relationship.person_id
                 FROM yichen_xingshi.relationship_records AS relationship
                 JOIN yichen_xingshi.relationship_person_identity_registry AS identity
                   ON identity.workspace_id = relationship.workspace_id
                  AND identity.person_id = relationship.person_id
                  AND identity.lifecycle_status = 'active'
                 WHERE relationship.person_id = $1
                 LIMIT 2 FOR SHARE OF relationship",
                &[&request.actor_person_id],
            )
            .map_err(storage)?;
        if actor_rows.len() != 1 {
            return Err(if actor_rows.is_empty() {
                XingshiFormalError::new(XingshiFormalErrorKind::NotFound)
            } else {
                integrity_error()
            });
        }
        let actor = actor_rows.pop().ok_or_else(integrity_error)?;
        let workspace_id = actor.get::<_, String>("workspace_id");
        let person_id = actor.get::<_, String>("person_id");
        require_active_core_person(&mut transaction, &workspace_id, &person_id)?;
        let decision = transaction
            .query_one(
                "SELECT groups.connector_manage AS allowed
                 FROM yichen_xingshi.relationship_records AS relationship
                 JOIN beichen_governance.permission_groups AS groups
                   ON groups.group_id = relationship.permission_group_id
                 WHERE relationship.workspace_id = $1 AND relationship.person_id = $2",
                &[&workspace_id, &person_id],
            )
            .map_err(storage)?;
        if !decision.get::<_, bool>("allowed") {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let row = transaction
            .query_one(
                "SELECT revision, source_refs_json
                 FROM yichen_xingshi.relationship_records
                 WHERE workspace_id = $1 AND person_id = $2 FOR UPDATE",
                &[&workspace_id, &person_id],
            )
            .map_err(storage)?;
        let relationship_revision = positive_u64(row.get::<_, i64>("revision"))?;
        let source_refs = row
            .get::<_, serde_json::Value>("source_refs_json")
            .as_array()
            .cloned()
            .ok_or_else(integrity_error)?;
        let mut identities = parse_own_qq_identity_refs(&source_refs)?;
        let audit_ref = qq_identity_audit_ref(request);
        let already_audited = source_refs
            .iter()
            .any(|value| value.as_str() == Some(audit_ref.as_str()));
        let mut changed = false;
        if !already_audited {
            match request.action {
                ChannelIdentityAction::List => {}
                ChannelIdentityAction::Add => {
                    changed = add_qq_identity(
                        &mut transaction,
                        &workspace_id,
                        &person_id,
                        &mut identities,
                        request.bot_qq.as_deref().ok_or_else(invalid_request)?,
                        request.owner_qq_id.as_deref().ok_or_else(invalid_request)?,
                    )?;
                }
                ChannelIdentityAction::Remove => {
                    changed = remove_qq_identity(
                        &mut transaction,
                        &workspace_id,
                        &person_id,
                        &mut identities,
                        request.bot_qq.as_deref().ok_or_else(invalid_request)?,
                        request.owner_qq_id.as_deref().ok_or_else(invalid_request)?,
                    )?;
                }
                ChannelIdentityAction::Replace => {
                    let source_bot = request.bot_qq.as_deref().ok_or_else(invalid_request)?;
                    let source_owner =
                        request.owner_qq_id.as_deref().ok_or_else(invalid_request)?;
                    let replacement_bot = request
                        .replacement_bot_qq
                        .as_deref()
                        .ok_or_else(invalid_request)?;
                    let replacement_owner = request
                        .replacement_owner_qq_id
                        .as_deref()
                        .ok_or_else(invalid_request)?;
                    let source_exists = identities.iter().any(|identity| {
                        identity.bot_qq == source_bot && identity.owner_qq_id == source_owner
                    });
                    let replacement_exists = identities.iter().any(|identity| {
                        identity.bot_qq == replacement_bot
                            && identity.owner_qq_id == replacement_owner
                    });
                    if source_bot == replacement_bot && source_owner == replacement_owner {
                        changed = false;
                    } else if !source_exists {
                        if replacement_exists {
                            changed = false;
                        } else {
                            return Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound));
                        }
                    } else {
                        let added = add_qq_identity(
                            &mut transaction,
                            &workspace_id,
                            &person_id,
                            &mut identities,
                            replacement_bot,
                            replacement_owner,
                        )?;
                        let removed = remove_qq_identity(
                            &mut transaction,
                            &workspace_id,
                            &person_id,
                            &mut identities,
                            source_bot,
                            source_owner,
                        )?;
                        changed = added || removed;
                    }
                }
            }
        }
        if changed {
            let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
            let active_refs = identities
                .iter()
                .map(own_qq_identity_source_ref)
                .collect::<Vec<_>>();
            let preserved_refs = source_refs
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|value| !value.starts_with("governance_own_qq_identity:v1:"))
                .chain(std::iter::once(audit_ref.as_str()))
                .chain(active_refs.iter().map(String::as_str))
                .collect::<Vec<_>>();
            let source_refs_json =
                serde_json::to_string(&preserved_refs).map_err(|_| integrity_error())?;
            let updated_revision = transaction
                .query_opt(
                    "UPDATE yichen_xingshi.relationship_records SET
                        source_refs_json = ($4::text)::jsonb,
                        revision = GREATEST(revision + 1, updated_at_unix_ms + 1, $5),
                        updated_at_unix_ms = GREATEST(
                            revision + 1, updated_at_unix_ms + 1, $5
                        )
                     WHERE workspace_id = $1 AND person_id = $2 AND revision = $3
                     RETURNING revision",
                    &[
                        &workspace_id,
                        &person_id,
                        &i64::try_from(relationship_revision).map_err(|_| integrity_error())?,
                        &source_refs_json,
                        &now,
                    ],
                )
                .map_err(storage)?
                .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?
                .get::<_, i64>("revision");
            let next_governance_revision =
                advance_governance_revision(&mut transaction, current_governance_revision)?;
            transaction.commit().map_err(storage)?;
            return Ok(ManageOwnChannelIdentitiesReceipt {
                person_id,
                identities,
                changed: true,
                relationship_revision: positive_u64(updated_revision)?,
                governance_revision: positive_u64(next_governance_revision)?,
            });
        }
        transaction.commit().map_err(storage)?;
        Ok(ManageOwnChannelIdentitiesReceipt {
            person_id,
            identities,
            changed: false,
            relationship_revision,
            governance_revision: positive_u64(current_governance_revision)?,
        })
    }

    pub fn installation_root_binding(
        &self,
    ) -> Result<Option<InstallationRootBinding>, XingshiFormalError> {
        let row = self
            .client()?
            .query_opt(
                "SELECT root.yichen_identity_id, root.workspace_id, root.person_id,
                        state.revision AS governance_revision
                 FROM beichen_governance.installation_root_binding AS root
                 CROSS JOIN beichen_governance.governance_state AS state
                 WHERE root.singleton AND state.singleton",
                &[],
            )
            .map_err(storage)?;
        row.map(|row| {
            Ok(InstallationRootBinding {
                yichen_identity_id: row.get("yichen_identity_id"),
                workspace_id: row.get("workspace_id"),
                person_id: row.get("person_id"),
                governance_revision: positive_u64(row.get::<_, i64>("governance_revision"))?,
            })
        })
        .transpose()
    }

    pub fn try_installation_root_binding(
        &self,
    ) -> Result<Option<InstallationRootBinding>, XingshiFormalError> {
        let mut client = self.try_client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
            .map_err(storage)?;
        let row = transaction.query_opt(
            "SELECT root.yichen_identity_id,root.workspace_id,root.person_id,state.revision AS governance_revision
             FROM beichen_governance.installation_root_binding AS root
             CROSS JOIN beichen_governance.governance_state AS state WHERE root.singleton AND state.singleton", &[],
        ).map_err(storage)?;
        let result = row
            .map(|row| {
                Ok(InstallationRootBinding {
                    yichen_identity_id: row.get("yichen_identity_id"),
                    workspace_id: row.get("workspace_id"),
                    person_id: row.get("person_id"),
                    governance_revision: positive_u64(row.get("governance_revision"))?,
                })
            })
            .transpose()?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    /// Read-only, bounded explanation for preserving old bootstrap attributes.
    pub fn bootstrap_objective_repair_disposition(
        &self,
        request: &BootstrapInstallationRootRequest,
    ) -> Result<BootstrapObjectiveRepairDisposition, XingshiFormalError> {
        validate_identifier(&request.workspace_id, 160)?;
        validate_person_id(&request.person_id)?;
        validate_identity_person_id(&request.yichen_identity_id)?;
        let mut client = self.try_client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        transaction
            .batch_execute("SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='100ms'")
            .map_err(storage)?;
        let row = transaction.query_opt(
            "SELECT record_id, person_id, revision, permission_group_id,
                    objective_identity_attributes_json, channel_identity_index_json,
                    creation_provenance_kind, creation_bootstrap_ref, source_refs_json,
                    created_at_unix_ms, updated_at_unix_ms, origin_run_id, origin_step_id, origin_item_index
             FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2",
            &[&request.workspace_id, &request.person_id],
        ).map_err(storage)?.ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        let disposition = bootstrap_objective_repair_decision(
            &mut transaction,
            request,
            &BootstrapIdentityHistoryState::from_row(&row)?,
        )?;
        transaction.commit().map_err(storage)?;
        Ok(disposition)
    }

    pub fn enroll_pending_external_core_for_proposal(
        &self,
        request: &EnrollPendingExternalCoreRequest,
    ) -> Result<ExternalCoreAdminRecord, XingshiFormalError> {
        validate_identity_person_id(&request.yichen_identity_id)?;
        validate_identifier(&request.proposal_id, 128)?;
        validate_person_id(&request.person_id)?;
        crate::self_identity::require_ordinary_person(&request.person_id)?;
        validate_credential_record_id(&request.credential_record_id)?;
        if request.credential_revision == 0 {
            return Err(invalid_request());
        }
        let credential_revision =
            i64::try_from(request.credential_revision).map_err(|_| invalid_request())?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current_revision = lock_governance_revision(&mut transaction)?;
        let proposal = transaction
            .query_opt(
                "SELECT proposal_kind, target_principal_kind, target_principal_id,
                        target_identity_person_id,
                        governance_revision, state, (deadline_at > now()) AS is_open
                 FROM beichen_governance.governance_proposals
                 WHERE proposal_id = $1 FOR UPDATE",
                &[&request.proposal_id],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
        if proposal.get::<_, String>("proposal_kind") != "add_external_core_admin"
            || proposal
                .get::<_, Option<String>>("target_principal_kind")
                .as_deref()
                != Some("person")
            || proposal
                .get::<_, Option<String>>("target_principal_id")
                .as_deref()
                != Some(request.person_id.as_str())
            || proposal
                .get::<_, Option<String>>("target_identity_person_id")
                .as_deref()
                != Some(request.yichen_identity_id.as_str())
            || !matches!(
                proposal.get::<_, String>("state").as_str(),
                "pending" | "approved"
            )
            || proposal.get::<_, i64>("governance_revision") != current_revision
            || (proposal.get::<_, String>("state") == "pending"
                && !proposal.get::<_, bool>("is_open"))
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        if transaction
            .query_opt(
                "SELECT 1 FROM beichen_governance.external_core_admins
                 WHERE person_id = $1 OR identity_person_id = $2 LIMIT 1",
                &[&request.person_id, &request.yichen_identity_id],
            )
            .map_err(storage)?
            .is_some()
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        ensure_active_person_exists(&mut transaction, &request.person_id)?;
        let workspace_id = transaction
            .query_opt(
                "SELECT workspace_id FROM beichen_governance.installation_root_binding
                 WHERE singleton FOR SHARE",
                &[],
            )
            .map_err(storage)?
            .map(|row| row.get::<_, String>("workspace_id"))
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
        // The exact authenticated native principal is frozen in the add-core
        // proposal.  Register its M2 lookup now, but leave the governance row
        // pending: a credential alone must never make the enrollee a voter.
        bind_frozen_enrollment_native_principal(
            &mut transaction,
            &workspace_id,
            &request.person_id,
            &request.yichen_identity_id,
            &request.proposal_id,
        )?;
        let row = transaction
            .query_one(
                "INSERT INTO beichen_governance.external_core_admins (
                    identity_person_id, person_id, status, credential_state,
                    credential_record_id, credential_revision, record_revision,
                    created_at, updated_at
                 ) VALUES ($1, $2, 'pending', 'ready', $3, $4, 1, now(), now())
                 RETURNING identity_person_id, person_id, status, credential_state,
                    credential_record_id, credential_revision, record_revision",
                &[
                    &request.yichen_identity_id,
                    &request.person_id,
                    &request.credential_record_id,
                    &credential_revision,
                ],
            )
            .map_err(storage)?;
        transaction.commit().map_err(storage)?;
        let mut record = row_to_external_core_without_governance(&row)?;
        record.governance_revision = positive_u64(current_revision)?;
        Ok(record)
    }

    pub fn create_governance_proposal(
        &self,
        request: &CreateGovernanceProposalRequest,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        self.create_governance_proposal_inner(request, None)
    }

    pub fn create_reflection_governance_proposal(
        &self,
        request: &CreateGovernanceProposalRequest,
        governance_request_id: &str,
        document_sha256: &str,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        if !matches!(
            request.kind,
            GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate
        ) || request.requested_by_person_id.is_some()
            || !governance_request_id.starts_with("NRG_")
            || governance_request_id.len() != 44
            || !governance_request_id[4..]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
            || document_sha256.len() != 64
            || !document_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid_request());
        }
        let proposal_id = format!(
            "GVP_{:x}",
            Sha256::digest(
                format!("reflection:{governance_request_id}:{document_sha256}").as_bytes()
            )
        );
        self.create_governance_proposal_inner(request, Some(proposal_id))
    }

    fn create_governance_proposal_inner(
        &self,
        request: &CreateGovernanceProposalRequest,
        reflection_proposal_id: Option<String>,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        validate_proposal_request(request)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let (governance_revision, beichen_enabled) = lock_governance_state(&mut transaction)?;
        if let Some(id) = reflection_proposal_id.as_ref()
            && transaction.query_opt(
                "SELECT proposal_id FROM beichen_governance.governance_proposals WHERE proposal_id = $1", &[id]
            ).map_err(storage)?.is_some()
        {
            let existing = load_proposal(&mut transaction, id)?;
            if existing.kind != request.kind
                || existing.candidate_ref != request.candidate_ref
                || existing.candidate_sha256 != request.candidate_sha256
                || existing.candidate_byte_length != request.candidate_byte_length
                || existing.base_revision != request.base_revision
            {
                return Err(integrity_error());
            }
            transaction.commit().map_err(storage)?;
            return Ok(existing);
        }
        validate_proposal_target(&mut transaction, request, beichen_enabled)?;
        let target_identity_person_id = match request.kind {
            GovernanceProposalKind::AddExternalCoreAdmin => Some(native_identity_for_core_target(
                &mut transaction,
                request
                    .target_person_id
                    .as_deref()
                    .ok_or_else(invalid_request)?,
            )?),
            _ => None,
        };
        let removal_destination_group_id = match request.kind {
            GovernanceProposalKind::RemoveExternalCoreAdmin => Some(
                request
                    .removal_destination_group_id
                    .clone()
                    .unwrap_or_else(|| NORMAL_ADMIN_GROUP_ID.to_owned()),
            ),
            _ => None,
        };
        let mut voters = active_external_core_voters(&mut transaction)?;
        if beichen_enabled && request.kind != GovernanceProposalKind::BeichenCoreSwitch {
            voters.push(("software".to_owned(), "beichen".to_owned()));
        }
        if matches!(
            request.kind,
            GovernanceProposalKind::AddExternalCoreAdmin
                | GovernanceProposalKind::RemoveExternalCoreAdmin
        ) {
            let target = request
                .target_person_id
                .as_deref()
                .ok_or_else(invalid_request)?;
            voters.retain(|(kind, id)| kind != "person" || id != target);
        }
        voters.sort();
        voters.dedup();
        if voters.is_empty() {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let (vote_rule, required_approvals) = proposal_rule(request.kind, voters.len())?;
        let proposal_id =
            reflection_proposal_id.unwrap_or_else(|| new_proposal_id(request, governance_revision));
        let candidate_byte_length =
            i64::try_from(request.candidate_byte_length).map_err(|_| invalid_request())?;
        let required_approvals_i32 = required_approvals
            .map(i32::try_from)
            .transpose()
            .map_err(|_| invalid_request())?;
        let target_kind = request.target_person_id.as_ref().map(|_| "person");
        let requested_by_kind = if request.requested_by_person_id.is_some() {
            "person"
        } else {
            "software"
        };
        let requested_by_id = request
            .requested_by_person_id
            .as_deref()
            .unwrap_or("beichen");
        transaction
            .execute(
                "WITH instant AS (SELECT clock_timestamp() AS value)
                 INSERT INTO beichen_governance.governance_proposals (
                    proposal_id, proposal_kind, target_principal_kind,
                    target_principal_id, target_identity_person_id,
                    desired_beichen_core_enabled,
                    requested_by_kind, requested_by_id, reason, candidate_ref,
                    candidate_sha256, candidate_byte_length, base_revision,
                    governance_revision, vote_rule, required_approvals, state,
                    created_at, deadline_at, removal_destination_group_id
                 ) SELECT
                    $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                    $13, $14, $15, $16, 'pending', instant.value,
                    instant.value + INTERVAL '168 hours', $17
                 FROM instant",
                &[
                    &proposal_id,
                    &request.kind.as_str(),
                    &target_kind,
                    &request.target_person_id,
                    &target_identity_person_id,
                    &request.desired_beichen_core_enabled,
                    &requested_by_kind,
                    &requested_by_id,
                    &request.reason,
                    &request.candidate_ref,
                    &request.candidate_sha256,
                    &candidate_byte_length,
                    &request.base_revision,
                    &governance_revision,
                    &vote_rule.as_str(),
                    &required_approvals_i32,
                    &removal_destination_group_id,
                ],
            )
            .map_err(storage)?;
        for (ordinal, (kind, id)) in voters.iter().enumerate() {
            let ordinal = i32::try_from(ordinal).map_err(|_| integrity_error())?;
            transaction
                .execute(
                    "INSERT INTO beichen_governance.governance_proposal_voters (
                        proposal_id, principal_kind, principal_id, ordinal
                     ) VALUES ($1, $2, $3, $4)",
                    &[&proposal_id, kind, id, &ordinal],
                )
                .map_err(storage)?;
        }
        let result = load_proposal(&mut transaction, &proposal_id)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn governance_proposal(
        &self,
        proposal_id: &str,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        validate_identifier(proposal_id, 128)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let proposal = reconcile_proposal(&mut transaction, proposal_id)?;
        transaction.commit().map_err(storage)?;
        Ok(proposal)
    }

    pub fn approved_add_core_proposal_for_target(
        &self,
        target_person_id: &str,
    ) -> Result<Option<GovernanceProposalRecord>, XingshiFormalError> {
        validate_person_id(target_person_id)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let proposal_id = transaction
            .query_opt(
                "SELECT proposal_id
                 FROM beichen_governance.governance_proposals
                 WHERE proposal_kind = 'add_external_core_admin'
                   AND target_principal_kind = 'person'
                   AND target_principal_id = $1
                   AND state = 'approved'
                 ORDER BY created_at DESC, proposal_id DESC
                 LIMIT 1 FOR UPDATE",
                &[&target_person_id],
            )
            .map_err(storage)?
            .map(|row| row.get::<_, String>("proposal_id"));
        let proposal = proposal_id
            .as_deref()
            .map(|proposal_id| reconcile_proposal(&mut transaction, proposal_id))
            .transpose()?;
        transaction.commit().map_err(storage)?;
        Ok(proposal.filter(|proposal| proposal.state == GovernanceProposalState::Approved))
    }

    pub fn list_governance_proposals(
        &self,
        limit: u32,
    ) -> Result<Vec<GovernanceProposalRecord>, XingshiFormalError> {
        if !(1..=200).contains(&limit) {
            return Err(invalid_request());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let limit = i64::from(limit);
        let ids = transaction
            .query(
                "SELECT proposal_id FROM beichen_governance.governance_proposals
                 ORDER BY created_at DESC, proposal_id DESC LIMIT $1",
                &[&limit],
            )
            .map_err(storage)?
            .iter()
            .map(|row| row.get::<_, String>("proposal_id"))
            .collect::<Vec<_>>();
        let mut proposals = Vec::with_capacity(ids.len());
        for proposal_id in ids {
            proposals.push(reconcile_proposal(&mut transaction, &proposal_id)?);
        }
        transaction.commit().map_err(storage)?;
        Ok(proposals)
    }

    pub fn governance_proposals_page(
        &self,
        limit: u32,
        offset: u64,
    ) -> Result<GovernanceSettingsPage<GovernanceProposalRecord>, XingshiFormalError> {
        let (limit_i64, offset_i64) = governance_settings_page_bounds(limit, offset)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let total = count_governance_rows(
            &mut transaction,
            "SELECT count(*) FROM beichen_governance.governance_proposals",
        )?;
        require_page_offset(total, offset)?;
        let ids = transaction
            .query(
                "SELECT proposal_id FROM beichen_governance.governance_proposals
                 ORDER BY created_at DESC, proposal_id DESC
                 LIMIT $1 OFFSET $2",
                &[&limit_i64, &offset_i64],
            )
            .map_err(storage)?
            .iter()
            .map(|row| row.get::<_, String>("proposal_id"))
            .collect::<Vec<_>>();
        let mut records = Vec::with_capacity(ids.len());
        for proposal_id in ids {
            records.push(reconcile_proposal(&mut transaction, &proposal_id)?);
        }
        transaction.commit().map_err(storage)?;
        Ok(GovernanceSettingsPage {
            records,
            total,
            offset,
            limit,
        })
    }

    pub fn list_recoverable_content_proposals(
        &self,
        limit: u32,
    ) -> Result<Vec<GovernanceProposalRecord>, XingshiFormalError> {
        if !(1..=200).contains(&limit) {
            return Err(invalid_request());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let limit = i64::from(limit);
        let ids = transaction
            .query(
                "SELECT proposal_id
                 FROM beichen_governance.governance_proposals
                 WHERE state IN ('approved', 'applying')
                   AND proposal_kind IN ('persona_update', 'work_mode_update', 'canvas_replace')
                 ORDER BY created_at, proposal_id LIMIT $1",
                &[&limit],
            )
            .map_err(storage)?
            .iter()
            .map(|row| row.get::<_, String>("proposal_id"))
            .collect::<Vec<_>>();
        let mut proposals = Vec::with_capacity(ids.len());
        for proposal_id in ids {
            proposals.push(load_proposal(&mut transaction, &proposal_id)?);
        }
        transaction.commit().map_err(storage)?;
        Ok(proposals)
    }

    pub fn cast_beichen_vote(
        &self,
        proposal_id: &str,
        decision: GovernanceVoteDecision,
    ) -> Result<GovernanceBeichenVoteOutcome, XingshiFormalError> {
        validate_identifier(proposal_id, 128)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current = reconcile_proposal(&mut transaction, proposal_id)?;
        if current.state != GovernanceProposalState::Pending {
            transaction.commit().map_err(storage)?;
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let enabled = transaction
            .query_one(
                "SELECT beichen_core_enabled FROM beichen_governance.governance_state
                 WHERE singleton FOR SHARE",
                &[],
            )
            .map_err(storage)?
            .get::<_, bool>("beichen_core_enabled");
        if !enabled
            || !current
                .voters
                .iter()
                .any(|voter| voter.principal_kind == "software" && voter.principal_id == "beichen")
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        transaction
            .execute(
                "INSERT INTO beichen_governance.governance_votes (
                    proposal_id, principal_kind, principal_id, decision,
                    reauth_receipt_id, cast_at
                 ) VALUES ($1, 'software', 'beichen', $2, NULL, now())",
                &[&proposal_id, &decision.as_str()],
            )
            .map_err(storage)?;
        let mut result = reconcile_proposal(&mut transaction, proposal_id)?;
        let apply_command = if result.state == GovernanceProposalState::Approved
            && is_content_proposal(result.kind)
        {
            let updated = transaction
                .execute(
                    "UPDATE beichen_governance.governance_proposals
                     SET state = 'applying'
                     WHERE proposal_id = $1 AND state = 'approved'",
                    &[&proposal_id],
                )
                .map_err(storage)?;
            if updated != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
            result = load_proposal(&mut transaction, proposal_id)?;
            Some(apply_command_from_proposal(&result))
        } else {
            None
        };
        transaction.commit().map_err(storage)?;
        Ok(GovernanceBeichenVoteOutcome {
            proposal: result,
            apply_command,
        })
    }

    pub fn cast_external_vote(
        &self,
        receipt: &VerifiedExternalVoteReceipt,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        validate_verified_vote_receipt(receipt)?;
        crate::self_identity::require_ordinary_person(&receipt.person_id)?;
        require_reauth_purpose(receipt.purpose, GovernanceReauthPurpose::Vote)?;
        let now_ms = unix_time_ms()?;
        if now_ms < receipt.issued_at_unix_ms || now_ms >= receipt.expires_at_unix_ms {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current = reconcile_proposal(&mut transaction, &receipt.proposal_id)?;
        if current.state != GovernanceProposalState::Pending
            || current.candidate_sha256 != receipt.candidate_sha256
            || !current.voters.iter().any(|voter| {
                voter.principal_kind == "person" && voter.principal_id == receipt.person_id
            })
        {
            transaction.commit().map_err(storage)?;
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let core = transaction
            .query_opt(
                "SELECT core.credential_revision
                 FROM beichen_governance.external_core_admins AS core
                 WHERE core.person_id = $1 AND core.status = 'active'
                   AND core.credential_state = 'ready'
                   AND EXISTS (
                       SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                       WHERE relationship.person_id = core.person_id
                         AND relationship.permission_group_id = $2
                   )
                 FOR UPDATE",
                &[&receipt.person_id, &CORE_ADMIN_GROUP_ID],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
        let credential_revision =
            i64::try_from(receipt.credential_revision).map_err(|_| invalid_request())?;
        if core.get::<_, i64>("credential_revision") != credential_revision {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        transaction
            .execute(
                "INSERT INTO beichen_governance.consumed_reauth_receipts (
                    receipt_id, proposal_id, person_id, candidate_sha256,
                    decision, credential_revision, governance_revision, consumed_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, now())",
                &[
                    &receipt.receipt_id,
                    &receipt.proposal_id,
                    &receipt.person_id,
                    &receipt.candidate_sha256,
                    &receipt.decision.as_str(),
                    &credential_revision,
                    &i64::try_from(current.governance_revision).map_err(|_| integrity_error())?,
                ],
            )
            .map_err(storage)?;
        transaction
            .execute(
                "INSERT INTO beichen_governance.governance_votes (
                    proposal_id, principal_kind, principal_id, decision,
                    reauth_receipt_id, cast_at
                 ) VALUES ($1, 'person', $2, $3, $4, now())",
                &[
                    &receipt.proposal_id,
                    &receipt.person_id,
                    &receipt.decision.as_str(),
                    &receipt.receipt_id,
                ],
            )
            .map_err(storage)?;
        let result = reconcile_proposal(&mut transaction, &receipt.proposal_id)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn adopt_content_proposal_with_override(
        &self,
        receipt: &VerifiedExternalVoteReceipt,
    ) -> Result<GovernanceOverrideAdoptionOutcome, XingshiFormalError> {
        validate_verified_vote_receipt(receipt)?;
        require_reauth_purpose(
            receipt.purpose,
            GovernanceReauthPurpose::OverrideContentAdopt,
        )?;
        let now_ms = unix_time_ms()?;
        if now_ms < receipt.issued_at_unix_ms || now_ms >= receipt.expires_at_unix_ms {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        if receipt.decision != GovernanceVoteDecision::Yes {
            return Err(invalid_request());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let current = reconcile_proposal(&mut transaction, &receipt.proposal_id)?;
        if current.state != GovernanceProposalState::Pending
            || !override_adoption_allowed(current.kind)
            || current.candidate_sha256 != receipt.candidate_sha256
            || !current.voters.iter().any(|voter| {
                voter.principal_kind == "person" && voter.principal_id == receipt.person_id
            })
        {
            transaction.commit().map_err(storage)?;
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let core = transaction
            .query_opt(
                "SELECT core.credential_revision
                 FROM beichen_governance.external_core_admins AS core
                 WHERE core.person_id = $1 AND core.status = 'active'
                   AND core.credential_state = 'ready'
                   AND EXISTS (
                       SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                       WHERE relationship.person_id = core.person_id
                         AND relationship.permission_group_id = $2
                   )
                 FOR UPDATE",
                &[&receipt.person_id, &CORE_ADMIN_GROUP_ID],
            )
            .map_err(storage)?
            .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
        let credential_revision =
            i64::try_from(receipt.credential_revision).map_err(|_| invalid_request())?;
        if core.get::<_, i64>("credential_revision") != credential_revision {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        transaction
            .execute(
                "INSERT INTO beichen_governance.consumed_reauth_receipts (
                    receipt_id, proposal_id, person_id, candidate_sha256,
                    decision, credential_revision, governance_revision, consumed_at
                 ) VALUES ($1, $2, $3, $4, 'yes', $5, $6, now())",
                &[
                    &receipt.receipt_id,
                    &receipt.proposal_id,
                    &receipt.person_id,
                    &receipt.candidate_sha256,
                    &credential_revision,
                    &i64::try_from(current.governance_revision).map_err(|_| integrity_error())?,
                ],
            )
            .map_err(storage)?;
        let updated = transaction
            .execute(
                "UPDATE beichen_governance.governance_proposals
                 SET state = 'applying'
                 WHERE proposal_id = $1 AND state = 'pending'",
                &[&receipt.proposal_id],
            )
            .map_err(storage)?;
        if updated != 1 {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        let proposal = load_proposal(&mut transaction, &receipt.proposal_id)?;
        let apply_command = apply_command_from_proposal(&proposal);
        transaction.commit().map_err(storage)?;
        Ok(GovernanceOverrideAdoptionOutcome {
            proposal,
            apply_command,
        })
    }

    pub fn apply_approved_governance_change(
        &self,
        proposal_id: &str,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        validate_identifier(proposal_id, 128)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let proposal = reconcile_proposal(&mut transaction, proposal_id)?;
        if proposal.state == GovernanceProposalState::Applied {
            transaction.commit().map_err(storage)?;
            return Ok(proposal);
        }
        if proposal.state != GovernanceProposalState::Approved {
            transaction.commit().map_err(storage)?;
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        let current_revision = lock_governance_revision(&mut transaction)?;
        if positive_u64(current_revision)? != proposal.governance_revision {
            transaction
                .execute(
                    "UPDATE beichen_governance.governance_proposals
                     SET state = 'invalidated' WHERE proposal_id = $1",
                    &[&proposal_id],
                )
                .map_err(storage)?;
            transaction.commit().map_err(storage)?;
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        match proposal.kind {
            GovernanceProposalKind::AddExternalCoreAdmin => {
                apply_add_external_core(&mut transaction, &proposal)?;
            }
            GovernanceProposalKind::RemoveExternalCoreAdmin => {
                apply_remove_external_core(&mut transaction, &proposal)?;
            }
            GovernanceProposalKind::BeichenCoreSwitch => {
                transaction
                    .execute(
                        "UPDATE beichen_governance.governance_state
                         SET beichen_core_enabled = $1, updated_at = now()
                         WHERE singleton",
                        &[&proposal
                            .desired_beichen_core_enabled
                            .ok_or_else(integrity_error)?],
                    )
                    .map_err(storage)?;
            }
            GovernanceProposalKind::PersonaUpdate
            | GovernanceProposalKind::WorkModeUpdate
            | GovernanceProposalKind::CanvasReplace => return Err(invalid_request()),
        }
        record_internal_apply_receipt(&mut transaction, &proposal)?;
        advance_governance_revision(&mut transaction, current_revision)?;
        let result = load_proposal(&mut transaction, proposal_id)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn prepare_content_apply(
        &self,
        proposal_id: &str,
    ) -> Result<GovernanceApplyCommand, XingshiFormalError> {
        validate_identifier(proposal_id, 128)?;
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let proposal = reconcile_proposal(&mut transaction, proposal_id)?;
        if !matches!(
            proposal.kind,
            GovernanceProposalKind::PersonaUpdate
                | GovernanceProposalKind::WorkModeUpdate
                | GovernanceProposalKind::CanvasReplace
        ) || !matches!(
            proposal.state,
            GovernanceProposalState::Approved | GovernanceProposalState::Applying
        ) {
            transaction.commit().map_err(storage)?;
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        if proposal.state == GovernanceProposalState::Approved {
            transaction
                .execute(
                    "UPDATE beichen_governance.governance_proposals
                     SET state = 'applying' WHERE proposal_id = $1 AND state = 'approved'",
                    &[&proposal_id],
                )
                .map_err(storage)?;
        }
        transaction.commit().map_err(storage)?;
        Ok(apply_command_from_proposal(&proposal))
    }

    pub fn record_content_apply_receipt(
        &self,
        request: &RecordGovernanceApplyReceiptRequest,
    ) -> Result<GovernanceProposalRecord, XingshiFormalError> {
        validate_identifier(&request.proposal_id, 128)?;
        validate_sha256(&request.candidate_sha256)?;
        validate_sha256(&request.owner_receipt_sha256)?;
        validate_apply_failure_code(request.applied, request.failure_code.as_deref())?;
        if request.governance_revision == 0 {
            return Err(invalid_request());
        }
        let mut client = self.client()?;
        let mut transaction = client.transaction().map_err(storage)?;
        let proposal = load_proposal(&mut transaction, &request.proposal_id)?;
        if let Some(existing) = transaction
            .query_opt(
                "SELECT candidate_sha256, governance_revision, outcome,
                        owner_receipt_sha256, failure_code
                 FROM beichen_governance.governance_apply_receipts
                 WHERE proposal_id = $1",
                &[&request.proposal_id],
            )
            .map_err(storage)?
        {
            let expected_outcome = if request.applied { "applied" } else { "failed" };
            // Legacy receipts did not retain the code; the original owner hash
            // still fences replay, and a replay must not backfill a guessed cause.
            if existing.get::<_, String>("candidate_sha256") == request.candidate_sha256
                && positive_u64(existing.get::<_, i64>("governance_revision"))?
                    == request.governance_revision
                && existing.get::<_, String>("outcome") == expected_outcome
                && existing.get::<_, String>("owner_receipt_sha256") == request.owner_receipt_sha256
                && existing
                    .get::<_, Option<String>>("failure_code")
                    .is_none_or(|code| Some(code.as_str()) == request.failure_code.as_deref())
            {
                transaction.commit().map_err(storage)?;
                return Ok(proposal);
            }
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if proposal.state != GovernanceProposalState::Applying
            || proposal.candidate_sha256 != request.candidate_sha256
            || proposal.governance_revision != request.governance_revision
        {
            return Err(XingshiFormalError::new(
                XingshiFormalErrorKind::InvalidTransition,
            ));
        }
        // The governance revision is fenced before the immutable command enters
        // `applying`. Once the owner effect may have happened, an unrelated
        // governance edit must not relabel that effect as invalidated.
        let outcome = if request.applied { "applied" } else { "failed" };
        let receipt_id = deterministic_apply_receipt_id(
            &request.proposal_id,
            &request.candidate_sha256,
            request.governance_revision,
            outcome,
            &request.owner_receipt_sha256,
        );
        transaction
            .execute(
                "INSERT INTO beichen_governance.governance_apply_receipts (
                    proposal_id, receipt_id, candidate_sha256, governance_revision,
                    outcome, owner_receipt_sha256, failure_code, recorded_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, now())",
                &[
                    &request.proposal_id,
                    &receipt_id,
                    &request.candidate_sha256,
                    &i64::try_from(request.governance_revision).map_err(|_| invalid_request())?,
                    &outcome,
                    &request.owner_receipt_sha256,
                    &request.failure_code,
                ],
            )
            .map_err(storage)?;
        transaction
            .execute(
                "UPDATE beichen_governance.governance_proposals SET state = $1
                 WHERE proposal_id = $2 AND state = 'applying'",
                &[
                    &(if request.applied {
                        "applied"
                    } else {
                        "apply_failed"
                    }),
                    &request.proposal_id,
                ],
            )
            .map_err(storage)?;
        let result = load_proposal(&mut transaction, &request.proposal_id)?;
        transaction.commit().map_err(storage)?;
        Ok(result)
    }

    pub fn content_apply_receipt(
        &self,
        proposal_id: &str,
    ) -> Result<Option<GovernanceApplyReceiptRecord>, XingshiFormalError> {
        validate_identifier(proposal_id, 128)?;
        self.client()?
            .query_opt(
                "SELECT proposal_id, receipt_id, candidate_sha256, governance_revision,
                        outcome, owner_receipt_sha256, failure_code
                 FROM beichen_governance.governance_apply_receipts
                 WHERE proposal_id = $1",
                &[&proposal_id],
            )
            .map_err(storage)?
            .map(|row| {
                let applied = match row.get::<_, String>("outcome").as_str() {
                    "applied" => true,
                    "failed" => false,
                    _ => return Err(integrity_error()),
                };
                let failure_code = row.get::<_, Option<String>>("failure_code");
                validate_apply_failure_code(applied, failure_code.as_deref())
                    .map_err(|_| integrity_error())?;
                Ok(GovernanceApplyReceiptRecord {
                    proposal_id: row.get("proposal_id"),
                    receipt_id: row.get("receipt_id"),
                    candidate_sha256: row.get("candidate_sha256"),
                    governance_revision: positive_u64(row.get::<_, i64>("governance_revision"))?,
                    applied,
                    owner_receipt_sha256: row.get("owner_receipt_sha256"),
                    failure_code,
                })
            })
            .transpose()
    }

    fn client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        self.client.lock().map_err(|_| integrity_error())
    }

    fn try_client(&self) -> Result<MutexGuard<'_, Client>, XingshiFormalError> {
        self.client.try_lock().map_err(|error| match error {
            std::sync::TryLockError::WouldBlock => {
                XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
            }
            std::sync::TryLockError::Poisoned(_) => integrity_error(),
        })
    }
}

fn validate_apply_failure_code(
    applied: bool,
    failure_code: Option<&str>,
) -> Result<(), XingshiFormalError> {
    let Some(code) = failure_code else {
        return Ok(());
    };
    if applied
        || !matches!(
            code,
            "beichen.governance.persona.base_revision_mismatch"
                | "beichen.governance.active_work_mode_delete_forbidden"
                | "beichen.governance.persona.active_work_modes_change_forbidden"
                | "beichen.governance.persona.capability_switch_change_forbidden"
                | "beichen.governance.candidate_integrity_mismatch"
                | "beichen.governance.content_apply_unavailable"
                | "beichen.governance.persona_fence_release_failed"
                | "beichen.governance.content_apply_failed"
        )
    {
        return Err(invalid_request());
    }
    Ok(())
}

fn row_to_permission_group(row: &Row) -> Result<PermissionGroupRecord, XingshiFormalError> {
    let mut group = row_to_permission_group_without_governance(row)?;
    group.governance_revision = positive_u64(row.get::<_, i64>("governance_revision"))?;
    Ok(group)
}

fn row_to_permission_group_without_governance(
    row: &Row,
) -> Result<PermissionGroupRecord, XingshiFormalError> {
    let mut hard_permissions = BTreeSet::new();
    for permission in HardPermission::ALL {
        if row.get::<_, bool>(permission.column()) {
            hard_permissions.insert(permission);
        }
    }
    Ok(PermissionGroupRecord {
        group_id: row.get("group_id"),
        display_name: row.get("display_name"),
        soft_prompt_description: row.get("soft_prompt_description"),
        builtin_kind: row.get("builtin_kind"),
        hard_permissions,
        group_revision: positive_u64(row.get::<_, i64>("group_revision"))?,
        governance_revision: 1,
    })
}

fn permission_values(permissions: &BTreeSet<HardPermission>) -> [bool; 12] {
    HardPermission::ALL.map(|permission| permissions.contains(&permission))
}

pub(crate) fn lock_governance_state(
    transaction: &mut Transaction<'_>,
) -> Result<(i64, bool), XingshiFormalError> {
    let row = transaction
        .query_opt(
            "SELECT revision, beichen_core_enabled
             FROM beichen_governance.governance_state
             WHERE singleton FOR UPDATE",
            &[],
        )
        .map_err(storage)?
        .ok_or_else(integrity_error)?;
    Ok((
        row.get::<_, i64>("revision"),
        row.get::<_, bool>("beichen_core_enabled"),
    ))
}

fn lock_governance_revision(transaction: &mut Transaction<'_>) -> Result<i64, XingshiFormalError> {
    lock_governance_state(transaction).map(|(revision, _)| revision)
}

fn require_expected_revision(current: i64, expected: u64) -> Result<(), XingshiFormalError> {
    if positive_u64(current)? == expected {
        Ok(())
    } else {
        Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
    }
}

fn advance_governance_revision(
    transaction: &mut Transaction<'_>,
    current: i64,
) -> Result<i64, XingshiFormalError> {
    let next = current.checked_add(1).ok_or_else(integrity_error)?;
    let updated = transaction
        .execute(
            "UPDATE beichen_governance.governance_state
             SET revision = $1, updated_at = now()
             WHERE singleton AND revision = $2",
            &[&next, &current],
        )
        .map_err(storage)?;
    if updated == 1 {
        Ok(next)
    } else {
        Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
    }
}

fn require_person_permission(
    transaction: &mut Transaction<'_>,
    person_id: &str,
    permission: HardPermission,
) -> Result<String, XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    let statement = format!(
        "SELECT relationship.permission_group_id, groups.{} AS allowed,
                core.status AS core_status, core.credential_state AS credential_state
         FROM yichen_xingshi.relationship_records AS relationship
         JOIN yichen_xingshi.relationship_person_identity_registry AS identity
           ON identity.workspace_id = relationship.workspace_id
          AND identity.person_id = relationship.person_id
          AND identity.lifecycle_status = 'active'
         JOIN beichen_governance.permission_groups AS groups
           ON groups.group_id = relationship.permission_group_id
         LEFT JOIN beichen_governance.external_core_admins AS core
           ON core.person_id = relationship.person_id
         WHERE relationship.person_id = $1 LIMIT 2",
        permission.column()
    );
    let rows = transaction
        .query(&statement, &[&person_id])
        .map_err(storage)?;
    if rows.len() != 1 {
        return Err(integrity_error());
    }
    let row = &rows[0];
    let group_id = row.get::<_, String>("permission_group_id");
    let core_ready = group_id != CORE_ADMIN_GROUP_ID
        || (row.get::<_, Option<String>>("core_status").as_deref() == Some("active")
            && row.get::<_, Option<String>>("credential_state").as_deref() == Some("ready"));
    if row.get::<_, bool>("allowed") && core_ready {
        Ok(group_id)
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn require_permission_subset(
    transaction: &mut Transaction<'_>,
    actor_group_id: &str,
    requested: &BTreeSet<HardPermission>,
) -> Result<(), XingshiFormalError> {
    let actor_permissions =
        group_permissions(transaction, actor_group_id)?.ok_or_else(integrity_error)?;
    if requested.is_subset(&actor_permissions) {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn require_assignable_permissions(
    requested: &BTreeSet<HardPermission>,
) -> Result<(), XingshiFormalError> {
    if requested
        .iter()
        .all(|permission| HardPermission::ASSIGNABLE.contains(permission))
    {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn require_group_permission_subset(
    transaction: &mut Transaction<'_>,
    actor_group_id: &str,
    target_group_id: &str,
) -> Result<(), XingshiFormalError> {
    let actor_permissions =
        group_permissions(transaction, actor_group_id)?.ok_or_else(integrity_error)?;
    let target_permissions = group_permissions(transaction, target_group_id)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    if target_permissions.is_subset(&actor_permissions) {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn group_permissions(
    transaction: &mut Transaction<'_>,
    group_id: &str,
) -> Result<Option<BTreeSet<HardPermission>>, XingshiFormalError> {
    let statement = format!(
        "SELECT {GROUP_SELECT_COLUMNS}
         FROM beichen_governance.permission_groups AS groups
         WHERE groups.group_id = $1"
    );
    let row = transaction
        .query_opt(&statement, &[&group_id])
        .map_err(storage)?;
    Ok(row.map(|row| {
        HardPermission::ALL
            .into_iter()
            .filter(|permission| row.get::<_, bool>(permission.column()))
            .collect()
    }))
}

fn ensure_group_has_no_protected_member(
    transaction: &mut Transaction<'_>,
    group_id: &str,
) -> Result<(), XingshiFormalError> {
    let protected = transaction
        .query_opt(
            "SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
             WHERE relationship.permission_group_id = $1 AND (
                EXISTS (
                    SELECT 1 FROM beichen_governance.installation_root_binding AS root
                    WHERE root.person_id = relationship.person_id
                ) OR EXISTS (
                    SELECT 1 FROM beichen_governance.external_core_admins AS core
                    WHERE core.person_id = relationship.person_id AND core.status = 'active'
                )
             ) LIMIT 1",
            &[&group_id],
        )
        .map_err(storage)?
        .is_some();
    if protected {
        Err(integrity_error())
    } else {
        Ok(())
    }
}

fn ensure_assignable_person(
    transaction: &mut Transaction<'_>,
    person_id: &str,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    let protected = transaction
        .query_opt(
            "SELECT 1 WHERE EXISTS (
                SELECT 1 FROM beichen_governance.installation_root_binding
                WHERE person_id = $1
             ) OR EXISTS (
                SELECT 1 FROM beichen_governance.external_core_admins
                WHERE person_id = $1 AND status = 'active'
             )",
            &[&person_id],
        )
        .map_err(storage)?
        .is_some();
    if protected {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    } else {
        Ok(())
    }
}

fn ensure_active_person_exists(
    transaction: &mut Transaction<'_>,
    person_id: &str,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    let count = transaction
        .query_one(
            "SELECT count(*)::bigint AS count
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             WHERE relationship.person_id = $1",
            &[&person_id],
        )
        .map_err(storage)?
        .get::<_, i64>("count");
    match count {
        1 => Ok(()),
        0 => Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound)),
        _ => Err(integrity_error()),
    }
}

fn require_installation_root_actor(
    transaction: &mut Transaction<'_>,
    actor_person_id: &str,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::require_ordinary_person(actor_person_id)?;
    if transaction
        .query_opt(
            "SELECT 1 FROM beichen_governance.installation_root_binding AS root
             JOIN beichen_governance.external_core_admins AS core
               ON core.person_id=root.person_id
             WHERE root.person_id=$1 AND core.status='active'
               AND core.credential_state='ready'",
            &[&actor_person_id],
        )
        .map_err(storage)?
        .is_some()
    {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn insert_override_event(
    transaction: &mut Transaction<'_>,
    actor_person_id: &str,
    action_kind: &str,
    target_person_id: Option<&str>,
    reason: &str,
    governance_revision: i64,
) -> Result<(), XingshiFormalError> {
    let event_id = format!(
        "GOVO_{:x}",
        Sha256::digest(
            [
                "beichen.governance.override.v1",
                actor_person_id,
                action_kind,
                target_person_id.unwrap_or(""),
                reason,
                &governance_revision.to_string(),
            ]
            .join("\0")
            .as_bytes(),
        )
    );
    transaction
        .execute(
            "INSERT INTO beichen_governance.governance_override_events
                (event_id, actor_person_id, action_kind, target_person_id,
                 reason, governance_revision, created_at)
             VALUES ($1,$2,$3,$4,$5,$6,now())",
            &[
                &event_id,
                &actor_person_id,
                &action_kind,
                &target_person_id,
                &reason,
                &governance_revision,
            ],
        )
        .map_err(storage)?;
    Ok(())
}

fn native_identity_for_core_target(
    transaction: &mut Transaction<'_>,
    person_id: &str,
) -> Result<String, XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    let selected = transaction.query_opt("SELECT identity_person_id FROM beichen_governance.external_core_admins WHERE person_id=$1", &[&person_id])
        .map_err(storage)?.and_then(|row| row.get::<_, Option<String>>("identity_person_id"));
    let rows = transaction
        .query(
            "SELECT binding.account_key, binding.account_value,
                    relationship.channel_identity_index_json ->> binding.account_key AS projected_value
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             JOIN beichen_governance.installation_root_binding AS root
               ON root.workspace_id = relationship.workspace_id
             JOIN yichen_xingshi.relationship_account_bindings AS binding
               ON binding.workspace_id=relationship.workspace_id
              AND binding.person_id=relationship.person_id
              AND binding.record_id=relationship.record_id
             WHERE relationship.person_id = $1 ORDER BY binding.account_key LIMIT 257",
            &[&person_id],
        )
        .map_err(storage)?;
    if rows.len() > 256 {
        return Err(integrity_error());
    }
    let mut candidates = Vec::new();
    for row in rows {
        let account: String = row.get("account_value");
        if validate_identity_person_id(&account).is_ok()
            && row.get::<_, String>("account_key")
                == runtime_identity_account_key(
                    YICHEN_NATIVE_INGRESS_DOMAIN,
                    BEICHEN_NATIVE_STABLE_ENDPOINT,
                    &account,
                )?
        {
            if row.get::<_, Option<String>>("projected_value").as_deref() != Some(account.as_str())
            {
                return Err(integrity_error());
            }
            candidates.push(account);
        }
    }
    if let Some(selected) = selected {
        if candidates.contains(&selected) {
            return Ok(selected);
        }
        return Err(integrity_error());
    }
    if candidates.len() == 1 {
        return Ok(candidates.remove(0));
    }
    Err(XingshiFormalError::new(
        XingshiFormalErrorKind::InvalidTransition,
    ))
}

fn update_relationship_group(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: &str,
    group_id: &str,
    expected_revision: i64,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records
             SET permission_group_id = $1,
                 revision = GREATEST(
                    revision + 1, updated_at_unix_ms + 1,
                    (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 ),
                 updated_at_unix_ms = GREATEST(
                    revision + 1, updated_at_unix_ms + 1,
                    (EXTRACT(EPOCH FROM clock_timestamp()) * 1000)::bigint
                 )
             WHERE workspace_id = $2 AND person_id = $3 AND revision = $4",
            &[&group_id, &workspace_id, &person_id, &expected_revision],
        )
        .map_err(storage)?;
    if updated == 1 {
        Ok(())
    } else {
        Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
    }
}

fn ensure_bootstrap_relationship(
    transaction: &mut Transaction<'_>,
    request: &BootstrapInstallationRootRequest,
) -> Result<(), XingshiFormalError> {
    let account_key = runtime_identity_account_key(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        &request.yichen_identity_id,
    )?;
    let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
    let bootstrap_ref = installation_bootstrap_ref(request);
    let source_ref = format!("system_bootstrap:{bootstrap_ref}");
    let existing = transaction
        .query_opt(
            "SELECT relationship.record_id, relationship.person_id,
                    relationship.revision, relationship.permission_group_id,
                    relationship.objective_identity_attributes_json,
                    relationship.channel_identity_index_json,
                    relationship.channel_identities_json,
                    relationship.creation_provenance_kind, relationship.creation_bootstrap_ref,
                    relationship.source_refs_json, relationship.created_at_unix_ms,
                    relationship.updated_at_unix_ms,
                    relationship.origin_run_id, relationship.origin_step_id, relationship.origin_item_index,
                    relationship.channel_identity_index_json ->> $3 AS account_value
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             WHERE relationship.workspace_id = $1 AND relationship.person_id = $2
             FOR UPDATE OF relationship",
            &[&request.workspace_id, &request.person_id, &account_key],
        )
        .map_err(storage)?;
    if let Some(existing) = existing {
        let account_value = existing.get::<_, Option<String>>("account_value");
        if account_value
            .as_deref()
            .is_some_and(|value| value != request.yichen_identity_id)
        {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        if account_value.is_none() {
            ensure_account_key_is_unbound(transaction, &request.workspace_id, &account_key)?;
        }
        let current_revision = existing.get::<_, i64>("revision");
        let original_objective_identity = serde_json::from_value::<BTreeMap<String, String>>(
            existing.get("objective_identity_attributes_json"),
        )
        .map_err(|_| integrity_error())?;
        let repair = bootstrap_objective_repair_decision(
            transaction,
            request,
            &BootstrapIdentityHistoryState::from_row(&existing)?,
        )?;
        let objective_identity =
            if repair == BootstrapObjectiveRepairDisposition::VerifiedGeneratedValues {
                BTreeMap::new()
            } else {
                original_objective_identity.clone()
            };
        let mut index: BTreeMap<String, String> =
            serde_json::from_value(existing.get("channel_identity_index_json"))
                .map_err(|_| integrity_error())?;
        index.insert(account_key.clone(), request.yichen_identity_id.clone());
        let original_channels: crate::ChannelIdentities =
            serde_json::from_value(existing.get("channel_identities_json"))
                .map_err(|_| integrity_error())?;
        let mut channels = crate::channel_identities::hydrate_channel_identities(
            original_channels.clone(),
            &index,
        );
        crate::channel_identities::upsert_channel_identity(
            &mut channels,
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            &request.yichen_identity_id,
            &[request.display_name.clone()],
            &BTreeMap::from([(
                "account_name".to_owned(),
                vec![request.account_name.clone()],
            )]),
        )?;
        crate::channel_identities::validate_channel_identities(&channels, &index)?;
        let needs_update = account_value.is_none()
            || existing.get::<_, String>("permission_group_id") != CORE_ADMIN_GROUP_ID
            || objective_identity != original_objective_identity
            || channels != original_channels;
        if needs_update {
            let objective_identity =
                serde_json::to_string(&objective_identity).map_err(|_| integrity_error())?;
            let channels = serde_json::to_string(&channels).map_err(|_| integrity_error())?;
            let updated = transaction
                .execute(
                    "UPDATE yichen_xingshi.relationship_records SET
                        channel_identity_index_json = channel_identity_index_json
                            || jsonb_build_object($4::text, $5::text),
                        source_refs_json = CASE
                            WHEN source_refs_json ? $6::text THEN source_refs_json
                            ELSE source_refs_json || jsonb_build_array($6::text)
                        END,
                        permission_group_id = $7,
                        objective_identity_attributes_json = ($9::text)::jsonb,
                        channel_identities_json = ($10::text)::jsonb,
                        revision = GREATEST(revision + 1, updated_at_unix_ms + 1, $8),
                        updated_at_unix_ms = GREATEST(
                            revision + 1, updated_at_unix_ms + 1, $8
                        )
                     WHERE workspace_id = $1 AND person_id = $2 AND revision = $3",
                    &[
                        &request.workspace_id,
                        &request.person_id,
                        &current_revision,
                        &account_key,
                        &request.yichen_identity_id,
                        &source_ref,
                        &CORE_ADMIN_GROUP_ID,
                        &now,
                        &objective_identity,
                        &channels,
                    ],
                )
                .map_err(storage)?;
            if updated != 1 {
                return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
            }
        }
        insert_account_binding(
            transaction,
            &request.workspace_id,
            &account_key,
            &request.yichen_identity_id,
            &request.person_id,
            now,
        )?;
        return Ok(());
    }
    if transaction
        .query_opt(
            "SELECT 1 FROM yichen_xingshi.relationship_person_identity_registry
             WHERE workspace_id = $1 AND person_id = $2",
            &[&request.workspace_id, &request.person_id],
        )
        .map_err(storage)?
        .is_some()
    {
        return Err(integrity_error());
    }
    ensure_account_key_is_unbound(transaction, &request.workspace_id, &account_key)?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.relationship_person_identity_registry
             (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
             VALUES ($1, $2, 'current', 'active', $3)",
            &[&request.workspace_id, &request.person_id, &now],
        )
        .map_err(storage)?;
    let accounts = serde_json::to_string(&BTreeMap::from([(
        account_key.clone(),
        request.yichen_identity_id.clone(),
    )]))
    .map_err(|_| integrity_error())?;
    let objective_identity = "{}";
    let mut channels = crate::ChannelIdentities::new();
    crate::channel_identities::upsert_channel_identity(
        &mut channels,
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        &request.yichen_identity_id,
        &[request.display_name.clone()],
        &BTreeMap::from([(
            "account_name".to_owned(),
            vec![request.account_name.clone()],
        )]),
    )?;
    let channels = serde_json::to_string(&channels).map_err(|_| integrity_error())?;
    let long_term_summary = format!("{}是本设备完成正式认证的安装根用户。", request.display_name);
    let source_refs = serde_json::to_string(&json!([source_ref])).map_err(|_| integrity_error())?;
    transaction
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records (
                workspace_id, record_id, person_id, occurred_week, source_refs_json,
                origin_run_id, origin_step_id, origin_item_index, revision,
                created_at_unix_ms, updated_at_unix_ms,
                objective_identity_attributes_json, channel_identity_index_json, channel_identities_json,
                objective_relationships_json, subjective_relationships_json,
                subjective_affinity, knowledge_and_experiences_json,
                long_term_summary, temporary_notes, person_relationships_json,
                permission_group_id, creation_provenance_kind, creation_bootstrap_ref
             ) VALUES (
                $1, $2, $2, 'system_bootstrap', ($4::text)::jsonb,
                NULL, NULL, NULL, $5,
                $5, $5,
                ($6::text)::jsonb, ($3::text)::jsonb, ($10::text)::jsonb,
                '[]'::jsonb, '[]'::jsonb,
                0, '[]'::jsonb,
                $7, NULL, '[]'::jsonb,
                $8, 'system_bootstrap', $9
             )",
            &[
                &request.workspace_id,
                &request.person_id,
                &accounts,
                &source_refs,
                &now,
                &objective_identity,
                &long_term_summary,
                &CORE_ADMIN_GROUP_ID,
                &bootstrap_ref,
                &channels,
            ],
        )
        .map_err(storage)?;
    insert_account_binding(
        transaction,
        &request.workspace_id,
        &account_key,
        &request.yichen_identity_id,
        &request.person_id,
        now,
    )
}

fn generated_bootstrap_objective_identity(
    request: &BootstrapInstallationRootRequest,
) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("real_name".to_owned(), request.display_name.clone()),
        (
            "objective_identity".to_owned(),
            request.display_name.clone(),
        ),
        ("account_name".to_owned(), request.account_name.clone()),
        ("display_name".to_owned(), request.display_name.clone()),
        (
            "yichen_native_principal_id".to_owned(),
            request.yichen_identity_id.clone(),
        ),
    ])
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
struct BootstrapIdentityHistoryState {
    record_id: String,
    person_id: String,
    revision: i64,
    created_at: i64,
    updated_at: i64,
    provenance: String,
    bootstrap_ref: Option<String>,
    source_refs: Vec<String>,
    objective: BTreeMap<String, String>,
    index: BTreeMap<String, String>,
    permission_group: Option<String>,
    origin_run: Option<String>,
    origin_step: Option<String>,
    origin_item: Option<i32>,
}

impl BootstrapIdentityHistoryState {
    fn from_row(row: &Row) -> Result<Self, XingshiFormalError> {
        Ok(Self {
            record_id: row.get("record_id"),
            person_id: row.get("person_id"),
            revision: row.get("revision"),
            created_at: row.get("created_at_unix_ms"),
            updated_at: row.get("updated_at_unix_ms"),
            provenance: row.get("creation_provenance_kind"),
            bootstrap_ref: row.get("creation_bootstrap_ref"),
            source_refs: serde_json::from_value(row.get("source_refs_json"))
                .map_err(|_| integrity_error())?,
            objective: serde_json::from_value(row.get("objective_identity_attributes_json"))
                .map_err(|_| integrity_error())?,
            index: serde_json::from_value(row.get("channel_identity_index_json"))
                .map_err(|_| integrity_error())?,
            permission_group: row.get("permission_group_id"),
            origin_run: row.get("origin_run_id"),
            origin_step: row.get("origin_step_id"),
            origin_item: row.get("origin_item_index"),
        })
    }

    fn matches_generated_origin(&self, request: &BootstrapInstallationRootRequest) -> bool {
        self.record_id == request.person_id
            && self.person_id == request.person_id
            && self.provenance == "system_bootstrap"
            && self.bootstrap_ref.as_deref() == Some(installation_bootstrap_ref(request).as_str())
            && self.objective == generated_bootstrap_objective_identity(request)
            && self.permission_group.as_deref() == Some(CORE_ADMIN_GROUP_ID)
            && self.origin_run.is_none()
            && self.origin_step.is_none()
            && self.origin_item.is_none()
    }
}

fn bootstrap_objective_repair_decision(
    transaction: &mut Transaction<'_>,
    request: &BootstrapInstallationRootRequest,
    current: &BootstrapIdentityHistoryState,
) -> Result<BootstrapObjectiveRepairDisposition, XingshiFormalError> {
    use BootstrapObjectiveRepairDisposition as Disposition;
    if current.objective.is_empty() {
        return Ok(Disposition::AlreadyEmpty);
    }
    if !current.matches_generated_origin(request) {
        return Ok(Disposition::ObjectiveValuesNotGenerated);
    }
    let protected = transaction.query_one(
        "SELECT EXISTS (
            SELECT 1 FROM yichen_xingshi.business_mutation_receipts
            WHERE workspace_id=$1 AND dataset='relationship_records' AND record_id=$2
              AND request_json -> 'payload' ? 'objective_identity_attributes'
         ) AS explicit_write,
         (EXISTS (SELECT 1 FROM yichen_xingshi.restore_receipts WHERE workspace_id=$1)
          OR EXISTS (SELECT 1 FROM yichen_xingshi.row_restore_receipts WHERE workspace_id=$1)) AS restored",
        &[&request.workspace_id, &current.record_id],
    ).map_err(storage)?;
    if protected.get::<_, bool>("explicit_write") {
        return Ok(Disposition::ExplicitObjectiveWrite);
    }
    if protected.get::<_, bool>("restored") {
        return Ok(Disposition::RestoredWorkspace);
    }
    // The normal ledger retains every relationship afterimage; backup pruning
    // removes a prefix. Require its original INSERT, not absence of user edits.
    let rows = transaction.query(
        "SELECT operation, jsonb_build_object(
            'record_id',row_json -> 'record_id', 'person_id',row_json -> 'person_id',
            'revision',row_json -> 'revision', 'created_at',row_json -> 'created_at_unix_ms',
            'updated_at',row_json -> 'updated_at_unix_ms', 'provenance',row_json -> 'creation_provenance_kind',
            'bootstrap_ref',row_json -> 'creation_bootstrap_ref', 'source_refs',row_json -> 'source_refs_json',
            'objective',row_json -> 'objective_identity_attributes_json', 'index',row_json -> 'channel_identity_index_json',
            'permission_group',row_json -> 'permission_group_id', 'origin_run',row_json -> 'origin_run_id',
            'origin_step',row_json -> 'origin_step_id', 'origin_item',row_json -> 'origin_item_index'
         ) AS identity_state
         FROM yichen_xingshi.backup_change_ledger
         WHERE workspace_id=$1 AND table_name='relationship_records' AND row_key=$2
         ORDER BY change_seq LIMIT 1025",
        &[&request.workspace_id, &request.person_id],
    ).map_err(storage)?;
    if rows.len() > 1024 {
        return Ok(Disposition::HistoryLimitExceeded);
    }
    let Some(first) = rows.first() else {
        return Ok(Disposition::GenesisUnavailable);
    };
    if first.get::<_, String>("operation") != "insert" {
        return Ok(Disposition::GenesisUnavailable);
    }
    let Ok(mut previous) =
        serde_json::from_value::<BootstrapIdentityHistoryState>(first.get("identity_state"))
    else {
        return Ok(Disposition::UnverifiedTransition);
    };
    let expected_ref = installation_bootstrap_ref(request);
    let original_key = runtime_identity_account_key(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        &request.yichen_identity_id,
    )?;
    if !previous.matches_generated_origin(request)
        || previous.source_refs != vec![format!("system_bootstrap:{expected_ref}")]
        || previous.index != BTreeMap::from([(original_key, request.yichen_identity_id.clone())])
        || previous.revision != previous.created_at
        || previous.updated_at != previous.created_at
    {
        return Ok(Disposition::GenesisUnavailable);
    }
    for row in rows.iter().skip(1) {
        let Ok(next) =
            serde_json::from_value::<BootstrapIdentityHistoryState>(row.get("identity_state"))
        else {
            return Ok(Disposition::UnverifiedTransition);
        };
        if row.get::<_, String>("operation") != "update"
            || !verified_bootstrap_identity_transition(request, &previous, &next)?
        {
            return Ok(Disposition::UnverifiedTransition);
        }
        previous = next;
    }
    if previous != *current {
        return Ok(Disposition::CurrentTailMismatch);
    }
    Ok(Disposition::VerifiedGeneratedValues)
}

fn verified_bootstrap_identity_transition(
    request: &BootstrapInstallationRootRequest,
    previous: &BootstrapIdentityHistoryState,
    next: &BootstrapIdentityHistoryState,
) -> Result<bool, XingshiFormalError> {
    if !next.matches_generated_origin(request) || next.created_at != previous.created_at {
        return Ok(false);
    }
    // Schema/profile hydration has an identical identity projection and does
    // not write objective values or advance its authoritative revision.
    if next == previous {
        return Ok(true);
    }
    if next.revision <= previous.revision
        || next.updated_at != next.revision
        || next.index.len() != previous.index.len() + 1
        || next.source_refs.len() != previous.source_refs.len() + 1
        || !previous
            .index
            .iter()
            .all(|(key, value)| next.index.get(key) == Some(value))
        || !next.source_refs.starts_with(&previous.source_refs)
    {
        return Ok(false);
    }
    let Some((key, account)) = next
        .index
        .iter()
        .find(|(key, _)| !previous.index.contains_key(*key))
    else {
        return Ok(false);
    };
    let Some(source) = next.source_refs.last() else {
        return Ok(false);
    };
    let native = validate_identity_person_id(account).is_ok()
        && *key
            == runtime_identity_account_key(
                YICHEN_NATIVE_INGRESS_DOMAIN,
                BEICHEN_NATIVE_STABLE_ENDPOINT,
                account,
            )?
        && *source
            == native_binding_source_ref(
                &request.workspace_id,
                &request.person_id,
                account,
                &request.person_id,
            );
    let alias = matches!(account.len(), 32 | 64)
        && account
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        && *source
            == format!(
                "authenticated_server_owner_binding:{}",
                sha256_fields(&[&request.workspace_id, &request.person_id, key])
            );
    Ok(native || alias)
}

/// Establish the native identity lookup which was frozen into an external-core
/// proposal.  This is deliberately narrower than `bind_native_principal`: the
/// proposal target and native principal are both checked before this helper is
/// reached, and it never advances governance state or grants core status.
fn bind_frozen_enrollment_native_principal(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: &str,
    native_principal_id: &str,
    proposal_id: &str,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    let account_key = runtime_identity_account_key(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        native_principal_id,
    )?;
    let current = transaction
        .query_opt(
            "SELECT relationship.revision,
                    relationship.channel_identity_index_json ->> $3 AS account_value
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             WHERE relationship.workspace_id = $1 AND relationship.person_id = $2
             FOR UPDATE OF relationship",
            &[&workspace_id, &person_id, &account_key],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    if let Some(account_value) = current.get::<_, Option<String>>("account_value") {
        if account_value != native_principal_id {
            return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
        }
        return ensure_account_binding_matches(
            transaction,
            workspace_id,
            &account_key,
            native_principal_id,
            person_id,
        );
    }
    ensure_account_key_is_unbound(transaction, workspace_id, &account_key)?;
    let relationship_revision = current.get::<_, i64>("revision");
    let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
    let source_ref = enrollment_native_binding_source_ref(
        workspace_id,
        person_id,
        native_principal_id,
        proposal_id,
    );
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
                channel_identity_index_json = channel_identity_index_json
                    || jsonb_build_object($4::text, $5::text),
                source_refs_json = CASE
                    WHEN source_refs_json ? $6::text THEN source_refs_json
                    ELSE source_refs_json || jsonb_build_array($6::text)
                END,
                revision = GREATEST(revision + 1, updated_at_unix_ms + 1, $7),
                updated_at_unix_ms = GREATEST(
                    revision + 1, updated_at_unix_ms + 1, $7
                )
             WHERE workspace_id = $1 AND person_id = $2 AND revision = $3",
            &[
                &workspace_id,
                &person_id,
                &relationship_revision,
                &account_key,
                &native_principal_id,
                &source_ref,
                &now,
            ],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    insert_account_binding(
        transaction,
        workspace_id,
        &account_key,
        native_principal_id,
        person_id,
        now,
    )?;
    synchronize_channel_details(
        transaction,
        workspace_id,
        person_id,
        Some((
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            native_principal_id,
        )),
        false,
    )?;
    Ok(())
}

fn require_active_core_person(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: &str,
) -> Result<(), XingshiFormalError> {
    crate::self_identity::require_ordinary_person(person_id)?;
    if transaction
        .query_opt(
            "SELECT 1
             FROM beichen_governance.external_core_admins AS core
             JOIN yichen_xingshi.relationship_records AS relationship
               ON relationship.workspace_id = $1 AND relationship.person_id = core.person_id
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             WHERE core.person_id = $2 AND core.status = 'active'
               AND core.credential_state = 'ready'
               AND relationship.permission_group_id = $3",
            &[&workspace_id, &person_id, &CORE_ADMIN_GROUP_ID],
        )
        .map_err(storage)?
        .is_some()
    {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn synchronize_channel_details(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: &str,
    account: Option<(&str, &str, &str)>,
    advance_revision: bool,
) -> Result<i64, XingshiFormalError> {
    let row = transaction.query_one(
        "SELECT revision,channel_identity_index_json,channel_identities_json FROM yichen_xingshi.relationship_records
         WHERE workspace_id=$1 AND person_id=$2 FOR UPDATE", &[&workspace_id, &person_id],
    ).map_err(storage)?;
    let index: BTreeMap<String, String> =
        serde_json::from_value(row.get("channel_identity_index_json"))
            .map_err(|_| integrity_error())?;
    let original: crate::ChannelIdentities =
        serde_json::from_value(row.get("channel_identities_json"))
            .map_err(|_| integrity_error())?;
    let mut details =
        crate::channel_identities::hydrate_channel_identities(original.clone(), &index);
    if let Some((domain, endpoint, id)) = account {
        crate::channel_identities::upsert_channel_identity(
            &mut details,
            domain,
            endpoint,
            id,
            &[],
            &BTreeMap::new(),
        )?;
    }
    crate::channel_identities::validate_channel_identities(&details, &index)?;
    let revision: i64 = row.get("revision");
    if details == original {
        return Ok(revision);
    }
    let details_json = serde_json::to_string(&details).map_err(|_| integrity_error())?;
    let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
    let row = transaction.query_opt(
        "UPDATE yichen_xingshi.relationship_records SET channel_identities_json=($4::text)::jsonb,
            revision=CASE WHEN $5 THEN GREATEST(revision+1,updated_at_unix_ms+1,$6) ELSE revision END,
            updated_at_unix_ms=CASE WHEN $5 THEN GREATEST(revision+1,updated_at_unix_ms+1,$6) ELSE updated_at_unix_ms END
         WHERE workspace_id=$1 AND person_id=$2 AND revision=$3 RETURNING revision",
        &[&workspace_id, &person_id, &revision, &details_json, &advance_revision, &now],
    ).map_err(storage)?.ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::Conflict))?;
    Ok(row.get("revision"))
}

fn ensure_account_key_is_unbound(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    account_key: &str,
) -> Result<(), XingshiFormalError> {
    if transaction
        .query_opt(
            "SELECT 1 FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id = $1 AND account_key = $2",
            &[&workspace_id, &account_key],
        )
        .map_err(storage)?
        .is_some()
    {
        Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
    } else {
        Ok(())
    }
}

fn ensure_account_binding_matches(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    account_key: &str,
    account_value: &str,
    person_id: &str,
) -> Result<(), XingshiFormalError> {
    let existing = transaction
        .query_opt(
            "SELECT binding.account_value, binding.record_id, binding.person_id,
                    relationship.channel_identity_index_json ->> binding.account_key
                        AS projected_value
             FROM yichen_xingshi.relationship_account_bindings AS binding
             JOIN yichen_xingshi.relationship_records AS relationship
               ON relationship.workspace_id = binding.workspace_id
              AND relationship.record_id = binding.record_id
              AND relationship.person_id = binding.person_id
             WHERE binding.workspace_id = $1 AND binding.account_key = $2",
            &[&workspace_id, &account_key],
        )
        .map_err(storage)?;
    if let Some(existing) = existing {
        if existing.get::<_, String>("account_value") == account_value
            && existing.get::<_, String>("person_id") == person_id
            && existing
                .get::<_, Option<String>>("projected_value")
                .as_deref()
                == Some(account_value)
        {
            return Ok(());
        }
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
    insert_account_binding(
        transaction,
        workspace_id,
        account_key,
        account_value,
        person_id,
        now,
    )
}

fn insert_account_binding(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    account_key: &str,
    account_value: &str,
    person_id: &str,
    now: i64,
) -> Result<(), XingshiFormalError> {
    let affected = transaction
        .execute(
            "INSERT INTO yichen_xingshi.relationship_account_bindings
             (workspace_id, account_key, account_value, record_id, person_id,
              created_at_unix_ms, updated_at_unix_ms)
             SELECT $1, $2, $3, relationship.record_id, relationship.person_id, $5, $5
             FROM yichen_xingshi.relationship_records AS relationship
             WHERE relationship.workspace_id = $1 AND relationship.person_id = $4
             ON CONFLICT (workspace_id, account_key) DO UPDATE
             SET updated_at_unix_ms = GREATEST(
                 yichen_xingshi.relationship_account_bindings.updated_at_unix_ms,
                 EXCLUDED.updated_at_unix_ms
             )
             WHERE yichen_xingshi.relationship_account_bindings.account_value
                       = EXCLUDED.account_value
               AND yichen_xingshi.relationship_account_bindings.record_id
                       = EXCLUDED.record_id
               AND yichen_xingshi.relationship_account_bindings.person_id
                       = EXCLUDED.person_id",
            &[
                &workspace_id,
                &account_key,
                &account_value,
                &person_id,
                &now,
            ],
        )
        .map_err(storage)?;
    if affected == 1 {
        Ok(())
    } else {
        Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
    }
}

fn installation_bootstrap_ref(request: &BootstrapInstallationRootRequest) -> String {
    sha256_fields(&[
        "beichen.installation-root.system-bootstrap.v1",
        &request.workspace_id,
        &request.person_id,
        &request.yichen_identity_id,
        &request.credential_record_id,
    ])
}

fn native_binding_source_ref(
    workspace_id: &str,
    person_id: &str,
    native_principal_id: &str,
    actor_person_id: &str,
) -> String {
    format!(
        "governance_native_device_binding:{}",
        sha256_fields(&[
            "beichen.native-device-binding.v1",
            workspace_id,
            person_id,
            native_principal_id,
            actor_person_id,
        ])
    )
}

fn enrollment_native_binding_source_ref(
    workspace_id: &str,
    person_id: &str,
    native_principal_id: &str,
    proposal_id: &str,
) -> String {
    format!(
        "governance_external_core_enrollment:{}",
        sha256_fields(&[
            "beichen.external-core-enrollment-binding.v1",
            workspace_id,
            person_id,
            native_principal_id,
            proposal_id,
        ])
    )
}

fn validate_qq_id(value: &str) -> Result<(), XingshiFormalError> {
    if (5..=20).contains(&value.len())
        && !value.starts_with('0')
        && value.bytes().all(|byte| byte.is_ascii_digit())
    {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn validate_qq_identity_manage_request(
    request: &ManageOwnChannelIdentitiesRequest,
) -> Result<(), XingshiFormalError> {
    let present = |value: &Option<String>| value.as_deref().map(validate_qq_id).transpose();
    present(&request.bot_qq)?;
    present(&request.owner_qq_id)?;
    present(&request.replacement_bot_qq)?;
    present(&request.replacement_owner_qq_id)?;
    let source_complete = request.bot_qq.is_some() && request.owner_qq_id.is_some();
    let replacement_complete =
        request.replacement_bot_qq.is_some() && request.replacement_owner_qq_id.is_some();
    let valid = match request.action {
        ChannelIdentityAction::List => {
            !source_complete
                && !replacement_complete
                && request.bot_qq.is_none()
                && request.owner_qq_id.is_none()
                && request.replacement_bot_qq.is_none()
                && request.replacement_owner_qq_id.is_none()
        }
        ChannelIdentityAction::Add | ChannelIdentityAction::Remove => {
            source_complete
                && request.replacement_bot_qq.is_none()
                && request.replacement_owner_qq_id.is_none()
        }
        ChannelIdentityAction::Replace => source_complete && replacement_complete,
    };
    if valid {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn own_qq_identity_source_ref(identity: &ChannelIdentity) -> String {
    format!(
        "governance_own_qq_identity:v1:{}:{}",
        identity.bot_qq, identity.owner_qq_id
    )
}

fn parse_own_qq_identity_refs(
    source_refs: &[serde_json::Value],
) -> Result<Vec<ChannelIdentity>, XingshiFormalError> {
    let mut identities = Vec::new();
    for value in source_refs {
        let Some(value) = value.as_str() else {
            return Err(integrity_error());
        };
        let Some(rest) = value.strip_prefix("governance_own_qq_identity:v1:") else {
            continue;
        };
        let Some((bot_qq, owner_qq_id)) = rest.split_once(':') else {
            return Err(integrity_error());
        };
        validate_qq_id(bot_qq)?;
        validate_qq_id(owner_qq_id)?;
        let identity = ChannelIdentity {
            bot_qq: bot_qq.to_owned(),
            owner_qq_id: owner_qq_id.to_owned(),
            account_key: runtime_identity_account_key(
                "external_channel",
                &format!("qq:{bot_qq}"),
                owner_qq_id,
            )?,
        };
        if identities.contains(&identity) {
            return Err(integrity_error());
        }
        identities.push(identity);
    }
    identities.sort_by(|left, right| {
        (&left.bot_qq, &left.owner_qq_id).cmp(&(&right.bot_qq, &right.owner_qq_id))
    });
    Ok(identities)
}

fn qq_identity_audit_ref(request: &ManageOwnChannelIdentitiesRequest) -> String {
    format!(
        "governance_channel_identity_audit:v1:{}:{}",
        match request.action {
            ChannelIdentityAction::List => "list",
            ChannelIdentityAction::Add => "add",
            ChannelIdentityAction::Remove => "remove",
            ChannelIdentityAction::Replace => "replace",
        },
        sha256_fields(&[
            "beichen.channel-identity-audit.v1",
            &request.actor_person_id,
            request.bot_qq.as_deref().unwrap_or(""),
            request.owner_qq_id.as_deref().unwrap_or(""),
            request.replacement_bot_qq.as_deref().unwrap_or(""),
            request.replacement_owner_qq_id.as_deref().unwrap_or(""),
            &request.audit_nonce,
        ])
    )
}

fn add_qq_identity(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: &str,
    identities: &mut Vec<ChannelIdentity>,
    bot_qq: &str,
    owner_qq_id: &str,
) -> Result<bool, XingshiFormalError> {
    let account_key =
        runtime_identity_account_key("external_channel", &format!("qq:{bot_qq}"), owner_qq_id)?;
    let identity = ChannelIdentity {
        bot_qq: bot_qq.to_owned(),
        owner_qq_id: owner_qq_id.to_owned(),
        account_key: account_key.clone(),
    };
    if identities.contains(&identity) {
        ensure_account_binding_matches(
            transaction,
            workspace_id,
            &account_key,
            owner_qq_id,
            person_id,
        )?;
        return Ok(false);
    }
    ensure_account_key_is_unbound(transaction, workspace_id, &account_key)?;
    let now = i64::try_from(unix_time_ms()?).map_err(|_| integrity_error())?;
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
                channel_identity_index_json = channel_identity_index_json
                    || jsonb_build_object($3::text, $4::text)
             WHERE workspace_id = $1 AND person_id = $2",
            &[&workspace_id, &person_id, &account_key, &owner_qq_id],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(integrity_error());
    }
    insert_account_binding(
        transaction,
        workspace_id,
        &account_key,
        owner_qq_id,
        person_id,
        now,
    )?;
    synchronize_channel_details(
        transaction,
        workspace_id,
        person_id,
        Some(("external_channel", &format!("qq:{bot_qq}"), owner_qq_id)),
        false,
    )?;
    identities.push(identity);
    identities.sort_by(|left, right| {
        (&left.bot_qq, &left.owner_qq_id).cmp(&(&right.bot_qq, &right.owner_qq_id))
    });
    Ok(true)
}

fn remove_qq_identity(
    transaction: &mut Transaction<'_>,
    workspace_id: &str,
    person_id: &str,
    identities: &mut Vec<ChannelIdentity>,
    bot_qq: &str,
    owner_qq_id: &str,
) -> Result<bool, XingshiFormalError> {
    let account_key =
        runtime_identity_account_key("external_channel", &format!("qq:{bot_qq}"), owner_qq_id)?;
    let Some(position) = identities
        .iter()
        .position(|identity| identity.bot_qq == bot_qq && identity.owner_qq_id == owner_qq_id)
    else {
        return Ok(false);
    };
    let remaining_sources = transaction
        .query_one(
            "SELECT count(*)::bigint AS count
             FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id = $1 AND person_id = $2
               AND account_key <> $3",
            &[&workspace_id, &person_id, &account_key],
        )
        .map_err(storage)?
        .get::<_, i64>("count");
    if remaining_sources < 1 {
        return Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict));
    }
    let deleted = transaction
        .execute(
            "DELETE FROM yichen_xingshi.relationship_account_bindings
             WHERE workspace_id = $1 AND account_key = $2 AND account_value = $3
               AND person_id = $4",
            &[&workspace_id, &account_key, &owner_qq_id, &person_id],
        )
        .map_err(storage)?;
    if deleted != 1 {
        return Err(integrity_error());
    }
    let updated = transaction
        .execute(
            "UPDATE yichen_xingshi.relationship_records SET
                channel_identity_index_json = channel_identity_index_json - $3::text
             WHERE workspace_id = $1 AND person_id = $2
               AND channel_identity_index_json ->> $3 = $4",
            &[&workspace_id, &person_id, &account_key, &owner_qq_id],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(integrity_error());
    }
    synchronize_channel_details(transaction, workspace_id, person_id, None, false)?;
    identities.remove(position);
    Ok(true)
}

fn sha256_fields(fields: &[&str]) -> String {
    let mut hash = Sha256::new();
    for field in fields {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

fn bootstrap_binding_is_complete(
    transaction: &mut Transaction<'_>,
    request: &BootstrapInstallationRootRequest,
) -> Result<bool, XingshiFormalError> {
    let credential_revision =
        i64::try_from(request.credential_revision).map_err(|_| invalid_request())?;
    let account_key = runtime_identity_account_key(
        YICHEN_NATIVE_INGRESS_DOMAIN,
        BEICHEN_NATIVE_STABLE_ENDPOINT,
        &request.yichen_identity_id,
    )?;
    Ok(transaction
        .query_opt(
            "SELECT 1 FROM beichen_governance.external_core_admins AS core
             JOIN yichen_xingshi.relationship_records AS relationship
               ON relationship.workspace_id = $1 AND relationship.person_id = core.person_id
             JOIN yichen_xingshi.relationship_account_bindings AS binding
               ON binding.workspace_id = relationship.workspace_id
              AND binding.record_id = relationship.record_id
              AND binding.person_id = relationship.person_id
             WHERE core.person_id = $2 AND core.identity_person_id = $3
               AND core.status = 'active' AND core.credential_state = 'ready'
               AND core.credential_record_id = $4 AND core.credential_revision = $5
               AND relationship.permission_group_id = $6
               AND binding.account_key = $7 AND binding.account_value = $3",
            &[
                &request.workspace_id,
                &request.person_id,
                &request.yichen_identity_id,
                &request.credential_record_id,
                &credential_revision,
                &CORE_ADMIN_GROUP_ID,
                &account_key,
            ],
        )
        .map_err(storage)?
        .is_some())
}

fn validate_group_change_request(
    actor_person_id: &str,
    group_id: &str,
    display_name: &str,
    soft_prompt_description: &str,
    expected_group_revision: u64,
    expected_governance_revision: u64,
) -> Result<(), XingshiFormalError> {
    validate_person_id(actor_person_id)?;
    validate_group_id(group_id)?;
    validate_group_text(display_name, 128, false)?;
    validate_group_text(soft_prompt_description, 1_024, true)?;
    if is_immutable_group(group_id)
        || expected_group_revision == 0
        || expected_governance_revision == 0
    {
        Err(invalid_request())
    } else {
        Ok(())
    }
}

fn validate_group_text(
    value: &str,
    max_len: usize,
    allow_empty: bool,
) -> Result<(), XingshiFormalError> {
    let trimmed = value.trim();
    if ((!allow_empty && trimmed.is_empty()) || trimmed.len() > max_len)
        || value.chars().any(char::is_control)
    {
        Err(invalid_request())
    } else {
        Ok(())
    }
}

fn is_fixed_group(group_id: &str) -> bool {
    matches!(
        group_id,
        CORE_ADMIN_GROUP_ID
            | NORMAL_ADMIN_GROUP_ID
            | USER_GROUP_ID
            | BLACKLIST_GROUP_ID
            | STRANGER_GROUP_ID
    )
}

fn is_immutable_group(group_id: &str) -> bool {
    matches!(group_id, CORE_ADMIN_GROUP_ID | STRANGER_GROUP_ID)
}

fn validate_proposal_request(
    request: &CreateGovernanceProposalRequest,
) -> Result<(), XingshiFormalError> {
    validate_bounded_text(&request.candidate_ref, 1_024)?;
    validate_group_text(&request.reason, 2_048, false)?;
    validate_sha256(&request.candidate_sha256)?;
    validate_bounded_text(&request.base_revision, 256)?;
    if let Some(person_id) = request.target_person_id.as_deref() {
        validate_person_id(person_id)?;
    }
    if let Some(identity_person_id) = request.target_identity_person_id.as_deref() {
        validate_identity_person_id(identity_person_id)?;
    }
    if let Some(person_id) = request.requested_by_person_id.as_deref() {
        validate_person_id(person_id)?;
    }
    if let Some(group_id) = request.removal_destination_group_id.as_deref() {
        validate_group_id(group_id)?;
    }
    match request.kind {
        GovernanceProposalKind::AddExternalCoreAdmin => {
            if request.target_person_id.is_none()
                || request.target_identity_person_id.is_some()
                || request.desired_beichen_core_enabled.is_some()
                || request.removal_destination_group_id.is_some()
            {
                return Err(invalid_request());
            }
        }
        GovernanceProposalKind::RemoveExternalCoreAdmin => {
            if request.target_person_id.is_none()
                || request.target_identity_person_id.is_some()
                || request.desired_beichen_core_enabled.is_some()
                || request.removal_destination_group_id.as_deref() == Some(CORE_ADMIN_GROUP_ID)
            {
                return Err(invalid_request());
            }
        }
        GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate => {
            if request.target_person_id.is_some()
                || request.target_identity_person_id.is_some()
                || request.desired_beichen_core_enabled.is_some()
                || request.removal_destination_group_id.is_some()
            {
                return Err(invalid_request());
            }
        }
        GovernanceProposalKind::CanvasReplace | GovernanceProposalKind::BeichenCoreSwitch => {
            return Err(invalid_request());
        }
    }
    Ok(())
}

fn validate_proposal_target(
    transaction: &mut Transaction<'_>,
    request: &CreateGovernanceProposalRequest,
    _beichen_enabled: bool,
) -> Result<(), XingshiFormalError> {
    match request.kind {
        GovernanceProposalKind::AddExternalCoreAdmin => {
            let target = request
                .target_person_id
                .as_deref()
                .ok_or_else(invalid_request)?;
            ensure_active_person_exists(transaction, target)?;
            let target_identity = native_identity_for_core_target(transaction, target)?;
            if transaction
                .query_opt(
                    "SELECT 1 FROM beichen_governance.external_core_admins
                     WHERE person_id = $1 OR identity_person_id = $2",
                    &[&target, &target_identity],
                )
                .map_err(storage)?
                .is_some()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        GovernanceProposalKind::RemoveExternalCoreAdmin => {
            let target = request
                .target_person_id
                .as_deref()
                .ok_or_else(invalid_request)?;
            if transaction
                .query_opt(
                    "SELECT 1 FROM beichen_governance.installation_root_binding
                     WHERE person_id = $1",
                    &[&target],
                )
                .map_err(storage)?
                .is_some()
            {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
            let active = transaction
                .query_opt(
                    "SELECT 1 FROM beichen_governance.external_core_admins
                     WHERE person_id = $1 AND status = 'active'",
                    &[&target],
                )
                .map_err(storage)?
                .is_some();
            let destination = request
                .removal_destination_group_id
                .as_deref()
                .unwrap_or(NORMAL_ADMIN_GROUP_ID);
            let destination_exists = transaction
                .query_opt(
                    "SELECT 1 FROM beichen_governance.permission_groups
                     WHERE group_id = $1 AND group_id <> $2",
                    &[&destination, &CORE_ADMIN_GROUP_ID],
                )
                .map_err(storage)?
                .is_some();
            if !active || !destination_exists {
                return Err(XingshiFormalError::new(
                    XingshiFormalErrorKind::InvalidTransition,
                ));
            }
        }
        GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate => {}
        GovernanceProposalKind::CanvasReplace | GovernanceProposalKind::BeichenCoreSwitch => {
            return Err(invalid_request());
        }
    }
    Ok(())
}

fn active_external_core_voters(
    transaction: &mut Transaction<'_>,
) -> Result<Vec<(String, String)>, XingshiFormalError> {
    let active = transaction
        .query(
            "SELECT core.person_id, core.status,
                    EXISTS (
                        SELECT 1 FROM yichen_xingshi.relationship_records AS relationship
                        WHERE relationship.person_id = core.person_id
                          AND relationship.permission_group_id = $1
                    ) AS in_core_group
             FROM beichen_governance.external_core_admins AS core
             ORDER BY core.person_id",
            &[&CORE_ADMIN_GROUP_ID],
        )
        .map_err(storage)?;
    let mut voters = Vec::with_capacity(active.len());
    for row in active {
        if !snapshot_eligible_status(&row.get::<_, String>("status"))? {
            continue;
        }
        if !row.get::<_, bool>("in_core_group") {
            return Err(integrity_error());
        }
        let person_id: String = row.get("person_id");
        crate::self_identity::require_ordinary_person(&person_id)?;
        voters.push(("person".to_owned(), person_id));
    }
    Ok(voters)
}

fn snapshot_eligible_status(status: &str) -> Result<bool, XingshiFormalError> {
    match status {
        "active" => Ok(true),
        "pending" | "removed" => Ok(false),
        _ => Err(integrity_error()),
    }
}

fn proposal_rule(
    kind: GovernanceProposalKind,
    voter_count: usize,
) -> Result<(GovernanceVoteRule, Option<usize>), XingshiFormalError> {
    if voter_count == 0 {
        return Err(invalid_request());
    }
    Ok(match kind {
        GovernanceProposalKind::AddExternalCoreAdmin
        | GovernanceProposalKind::RemoveExternalCoreAdmin => {
            (GovernanceVoteRule::Unanimous, Some(voter_count))
        }
        GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate => (
            GovernanceVoteRule::StrictTwoThirds,
            Some((2 * voter_count) / 3 + 1),
        ),
        GovernanceProposalKind::CanvasReplace | GovernanceProposalKind::BeichenCoreSwitch => {
            return Err(invalid_request());
        }
    })
}

fn new_proposal_id(request: &CreateGovernanceProposalRequest, revision: i64) -> String {
    let sequence = GOVERNANCE_PROPOSAL_ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut hash = Sha256::new();
    hash.update(b"beichen.governance.proposal.v1\0");
    hash.update(request.kind.as_str().as_bytes());
    hash.update([0]);
    hash.update(request.candidate_sha256.as_bytes());
    hash.update([0]);
    hash.update(request.target_person_id.as_deref().unwrap_or("").as_bytes());
    hash.update([0]);
    hash.update(
        request
            .target_identity_person_id
            .as_deref()
            .unwrap_or("")
            .as_bytes(),
    );
    hash.update([0]);
    hash.update(revision.to_le_bytes());
    hash.update(sequence.to_le_bytes());
    hash.update(now.to_le_bytes());
    format!("GVP_{:x}", hash.finalize())
}

fn load_proposal(
    transaction: &mut Transaction<'_>,
    proposal_id: &str,
) -> Result<GovernanceProposalRecord, XingshiFormalError> {
    let row = transaction
        .query_opt(
            "SELECT proposal_id, proposal_kind, target_principal_id,
                    target_identity_person_id,
                    desired_beichen_core_enabled, removal_destination_group_id, reason,
                    candidate_ref, candidate_sha256, candidate_byte_length,
                    base_revision, governance_revision, vote_rule,
                    required_approvals, state,
                    (EXTRACT(EPOCH FROM created_at) * 1000)::bigint AS created_at_unix_ms,
                    (EXTRACT(EPOCH FROM deadline_at) * 1000)::bigint AS deadline_at_unix_ms
             FROM beichen_governance.governance_proposals
             WHERE proposal_id = $1",
            &[&proposal_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    let voters = transaction
        .query(
            "SELECT principal_kind, principal_id, ordinal
             FROM beichen_governance.governance_proposal_voters
             WHERE proposal_id = $1 ORDER BY ordinal",
            &[&proposal_id],
        )
        .map_err(storage)?
        .iter()
        .map(|row| {
            Ok(GovernanceVoterSnapshot {
                principal_kind: row.get("principal_kind"),
                principal_id: row.get("principal_id"),
                ordinal: u32::try_from(row.get::<_, i32>("ordinal"))
                    .map_err(|_| integrity_error())?,
            })
        })
        .collect::<Result<Vec<_>, XingshiFormalError>>()?;
    let votes = transaction
        .query(
            "SELECT principal_kind, principal_id, decision, reauth_receipt_id,
                    (EXTRACT(EPOCH FROM cast_at) * 1000)::bigint AS cast_at_unix_ms
             FROM beichen_governance.governance_votes
             WHERE proposal_id = $1 ORDER BY cast_at, principal_kind, principal_id",
            &[&proposal_id],
        )
        .map_err(storage)?
        .iter()
        .map(row_to_vote)
        .collect::<Result<Vec<_>, XingshiFormalError>>()?;
    let candidate_byte_length = row.get::<_, i64>("candidate_byte_length");
    let created_at = row.get::<_, i64>("created_at_unix_ms");
    let deadline_at = row.get::<_, i64>("deadline_at_unix_ms");
    Ok(GovernanceProposalRecord {
        proposal_id: row.get("proposal_id"),
        kind: row.get::<_, String>("proposal_kind").parse()?,
        target_person_id: row.get("target_principal_id"),
        target_identity_person_id: row.get("target_identity_person_id"),
        desired_beichen_core_enabled: row.get("desired_beichen_core_enabled"),
        removal_destination_group_id: row.get("removal_destination_group_id"),
        reason: row.get("reason"),
        candidate_ref: row.get("candidate_ref"),
        candidate_sha256: row.get("candidate_sha256"),
        candidate_byte_length: u64::try_from(candidate_byte_length)
            .map_err(|_| integrity_error())?,
        base_revision: row.get("base_revision"),
        governance_revision: positive_u64(row.get::<_, i64>("governance_revision"))?,
        vote_rule: parse_vote_rule(&row.get::<_, String>("vote_rule"))?,
        required_approvals: row
            .get::<_, Option<i32>>("required_approvals")
            .map(u32::try_from)
            .transpose()
            .map_err(|_| integrity_error())?,
        state: parse_proposal_state(&row.get::<_, String>("state"))?,
        created_at_unix_ms: u64::try_from(created_at).map_err(|_| integrity_error())?,
        deadline_at_unix_ms: u64::try_from(deadline_at).map_err(|_| integrity_error())?,
        voters,
        votes,
    })
}

fn row_to_vote(row: &Row) -> Result<GovernanceVoteRecord, XingshiFormalError> {
    Ok(GovernanceVoteRecord {
        principal_kind: row.get("principal_kind"),
        principal_id: row.get("principal_id"),
        decision: match row.get::<_, String>("decision").as_str() {
            "yes" => GovernanceVoteDecision::Yes,
            "no" => GovernanceVoteDecision::No,
            _ => return Err(integrity_error()),
        },
        cast_at_unix_ms: u64::try_from(row.get::<_, i64>("cast_at_unix_ms"))
            .map_err(|_| integrity_error())?,
        reauth_receipt_id: row.get("reauth_receipt_id"),
    })
}

fn reconcile_proposal(
    transaction: &mut Transaction<'_>,
    proposal_id: &str,
) -> Result<GovernanceProposalRecord, XingshiFormalError> {
    transaction
        .query_opt(
            "SELECT proposal_id FROM beichen_governance.governance_proposals
             WHERE proposal_id = $1 FOR UPDATE",
            &[&proposal_id],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::NotFound))?;
    let proposal = load_proposal(transaction, proposal_id)?;
    if matches!(
        proposal.state,
        GovernanceProposalState::Rejected
            | GovernanceProposalState::Expired
            | GovernanceProposalState::Invalidated
            | GovernanceProposalState::Applied
            | GovernanceProposalState::ApplyFailed
            | GovernanceProposalState::Applying
    ) {
        return Ok(proposal);
    }
    let state = transaction
        .query_one(
            "SELECT revision,
                    (now() >= to_timestamp(($1::bigint)::double precision / 1000.0)) AS expired
             FROM beichen_governance.governance_state WHERE singleton FOR SHARE",
            &[&i64::try_from(proposal.deadline_at_unix_ms).map_err(|_| integrity_error())?],
        )
        .map_err(storage)?;
    let current_revision = positive_u64(state.get::<_, i64>("revision"))?;
    let next_state = if proposal.governance_revision != current_revision {
        Some(GovernanceProposalState::Invalidated)
    } else if state.get::<_, bool>("expired") {
        Some(GovernanceProposalState::Expired)
    } else {
        decision_state(&proposal)?
    };
    if let Some(next_state) = next_state {
        transaction
            .execute(
                "UPDATE beichen_governance.governance_proposals SET state = $1
                 WHERE proposal_id = $2",
                &[&next_state.as_str(), &proposal_id],
            )
            .map_err(storage)?;
        load_proposal(transaction, proposal_id)
    } else {
        Ok(proposal)
    }
}

fn decision_state(
    proposal: &GovernanceProposalRecord,
) -> Result<Option<GovernanceProposalState>, XingshiFormalError> {
    let yes = proposal
        .votes
        .iter()
        .filter(|vote| vote.decision == GovernanceVoteDecision::Yes)
        .count();
    let no = proposal.votes.len().saturating_sub(yes);
    if proposal.votes.len() > proposal.voters.len() {
        return Err(integrity_error());
    }
    let remaining = proposal.voters.len() - proposal.votes.len();
    Ok(match proposal.vote_rule {
        GovernanceVoteRule::Unanimous => {
            if no > 0 {
                Some(GovernanceProposalState::Rejected)
            } else if yes == proposal.voters.len() {
                Some(GovernanceProposalState::Approved)
            } else {
                None
            }
        }
        GovernanceVoteRule::StrictTwoThirds => {
            let required = proposal
                .required_approvals
                .map(|value| value as usize)
                .ok_or_else(integrity_error)?;
            if yes >= required {
                Some(GovernanceProposalState::Approved)
            } else if yes + remaining < required {
                Some(GovernanceProposalState::Rejected)
            } else {
                None
            }
        }
        GovernanceVoteRule::AllVotersMajority => {
            if proposal.votes.len() == proposal.voters.len() {
                Some(if yes > no {
                    GovernanceProposalState::Approved
                } else {
                    GovernanceProposalState::Rejected
                })
            } else {
                None
            }
        }
    })
}

fn parse_vote_rule(value: &str) -> Result<GovernanceVoteRule, XingshiFormalError> {
    match value {
        "unanimous" => Ok(GovernanceVoteRule::Unanimous),
        "strict_two_thirds" => Ok(GovernanceVoteRule::StrictTwoThirds),
        "all_voters_majority" => Ok(GovernanceVoteRule::AllVotersMajority),
        _ => Err(integrity_error()),
    }
}

fn parse_proposal_state(value: &str) -> Result<GovernanceProposalState, XingshiFormalError> {
    match value {
        "pending" => Ok(GovernanceProposalState::Pending),
        "approved" => Ok(GovernanceProposalState::Approved),
        "rejected" => Ok(GovernanceProposalState::Rejected),
        "expired" => Ok(GovernanceProposalState::Expired),
        "invalidated" => Ok(GovernanceProposalState::Invalidated),
        "applying" => Ok(GovernanceProposalState::Applying),
        "applied" => Ok(GovernanceProposalState::Applied),
        "apply_failed" => Ok(GovernanceProposalState::ApplyFailed),
        _ => Err(integrity_error()),
    }
}

fn validate_identity_person_id(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn validate_sha256(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn validate_bounded_text(value: &str, max_len: usize) -> Result<(), XingshiFormalError> {
    if value.trim().is_empty() || value.len() > max_len || value.chars().any(char::is_control) {
        Err(invalid_request())
    } else {
        Ok(())
    }
}

fn validate_verified_vote_receipt(
    receipt: &VerifiedExternalVoteReceipt,
) -> Result<(), XingshiFormalError> {
    validate_identifier(&receipt.receipt_id, 128)?;
    validate_person_id(&receipt.person_id)?;
    validate_identifier(&receipt.proposal_id, 128)?;
    validate_sha256(&receipt.candidate_sha256)?;
    if receipt.credential_revision == 0
        || receipt.issued_at_unix_ms == 0
        || receipt.expires_at_unix_ms <= receipt.issued_at_unix_ms
    {
        Err(invalid_request())
    } else {
        Ok(())
    }
}

fn unix_time_ms() -> Result<u64, XingshiFormalError> {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| integrity_error())?
        .as_millis();
    u64::try_from(millis).map_err(|_| integrity_error())
}

fn unique_relationship_for_update(
    transaction: &mut Transaction<'_>,
    person_id: &str,
) -> Result<(String, i64, String), XingshiFormalError> {
    let rows = transaction
        .query(
            "SELECT relationship.workspace_id, relationship.revision,
                    relationship.permission_group_id
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_person_identity_registry AS identity
               ON identity.workspace_id = relationship.workspace_id
              AND identity.person_id = relationship.person_id
              AND identity.lifecycle_status = 'active'
             WHERE relationship.person_id = $1 FOR UPDATE OF relationship",
            &[&person_id],
        )
        .map_err(storage)?;
    if rows.len() != 1 {
        return if rows.is_empty() {
            Err(XingshiFormalError::new(XingshiFormalErrorKind::NotFound))
        } else {
            Err(integrity_error())
        };
    }
    Ok((
        rows[0].get("workspace_id"),
        rows[0].get("revision"),
        rows[0].get("permission_group_id"),
    ))
}

fn apply_add_external_core(
    transaction: &mut Transaction<'_>,
    proposal: &GovernanceProposalRecord,
) -> Result<(), XingshiFormalError> {
    let target = proposal
        .target_person_id
        .as_deref()
        .ok_or_else(integrity_error)?;
    let target_identity = proposal
        .target_identity_person_id
        .as_deref()
        .ok_or_else(integrity_error)?;
    let core = transaction
        .query_opt(
            "SELECT credential_state FROM beichen_governance.external_core_admins
             WHERE person_id = $1 AND identity_person_id = $2
               AND status = 'pending' FOR UPDATE",
            &[&target, &target_identity],
        )
        .map_err(storage)?
        .ok_or_else(|| XingshiFormalError::new(XingshiFormalErrorKind::InvalidTransition))?;
    if core.get::<_, String>("credential_state") != "ready" {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let (workspace_id, relationship_revision, _) =
        unique_relationship_for_update(transaction, target)?;
    transaction
        .execute(
            "UPDATE beichen_governance.external_core_admins
             SET status = 'active', record_revision = record_revision + 1, updated_at = now()
             WHERE person_id = $1 AND status = 'pending'",
            &[&target],
        )
        .map_err(storage)?;
    update_relationship_group(
        transaction,
        &workspace_id,
        target,
        CORE_ADMIN_GROUP_ID,
        relationship_revision,
    )
}

fn apply_remove_external_core(
    transaction: &mut Transaction<'_>,
    proposal: &GovernanceProposalRecord,
) -> Result<(), XingshiFormalError> {
    let target = proposal
        .target_person_id
        .as_deref()
        .ok_or_else(integrity_error)?;
    if transaction
        .query_opt(
            "SELECT 1 FROM beichen_governance.installation_root_binding
             WHERE person_id = $1",
            &[&target],
        )
        .map_err(storage)?
        .is_some()
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let destination = proposal
        .removal_destination_group_id
        .as_deref()
        .ok_or_else(integrity_error)?;
    if destination == CORE_ADMIN_GROUP_ID
        || transaction
            .query_opt(
                "SELECT 1 FROM beichen_governance.permission_groups WHERE group_id = $1",
                &[&destination],
            )
            .map_err(storage)?
            .is_none()
    {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    let (workspace_id, relationship_revision, current_group) =
        unique_relationship_for_update(transaction, target)?;
    if current_group != CORE_ADMIN_GROUP_ID {
        return Err(integrity_error());
    }
    let updated = transaction
        .execute(
            "UPDATE beichen_governance.external_core_admins
             SET status = 'removed', credential_state = 'revoked',
                 record_revision = record_revision + 1, updated_at = now()
             WHERE person_id = $1 AND status = 'active'",
            &[&target],
        )
        .map_err(storage)?;
    if updated != 1 {
        return Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ));
    }
    update_relationship_group(
        transaction,
        &workspace_id,
        target,
        destination,
        relationship_revision,
    )
}

fn record_internal_apply_receipt(
    transaction: &mut Transaction<'_>,
    proposal: &GovernanceProposalRecord,
) -> Result<(), XingshiFormalError> {
    let mut owner_hash = Sha256::new();
    owner_hash.update(b"beichen.governance.internal-owner-apply.v1\0");
    owner_hash.update(proposal.proposal_id.as_bytes());
    owner_hash.update([0]);
    owner_hash.update(proposal.kind.as_str().as_bytes());
    owner_hash.update([0]);
    owner_hash.update(proposal.candidate_sha256.as_bytes());
    let owner_receipt_sha256 = format!("{:x}", owner_hash.finalize());
    let receipt_id = deterministic_apply_receipt_id(
        &proposal.proposal_id,
        &proposal.candidate_sha256,
        proposal.governance_revision,
        "applied",
        &owner_receipt_sha256,
    );
    transaction
        .execute(
            "INSERT INTO beichen_governance.governance_apply_receipts (
                proposal_id, receipt_id, candidate_sha256, governance_revision,
                outcome, owner_receipt_sha256, recorded_at
             ) VALUES ($1, $2, $3, $4, 'applied', $5, now())",
            &[
                &proposal.proposal_id,
                &receipt_id,
                &proposal.candidate_sha256,
                &i64::try_from(proposal.governance_revision).map_err(|_| integrity_error())?,
                &owner_receipt_sha256,
            ],
        )
        .map_err(storage)?;
    let updated = transaction
        .execute(
            "UPDATE beichen_governance.governance_proposals SET state = 'applied'
             WHERE proposal_id = $1 AND state = 'approved'",
            &[&proposal.proposal_id],
        )
        .map_err(storage)?;
    if updated == 1 {
        Ok(())
    } else {
        Err(XingshiFormalError::new(XingshiFormalErrorKind::Conflict))
    }
}

fn deterministic_apply_receipt_id(
    proposal_id: &str,
    candidate_sha256: &str,
    governance_revision: u64,
    outcome: &str,
    owner_receipt_sha256: &str,
) -> String {
    let mut hash = Sha256::new();
    for field in [
        "beichen.governance.apply-receipt.v1",
        proposal_id,
        candidate_sha256,
        outcome,
        owner_receipt_sha256,
    ] {
        hash.update(field.as_bytes());
        hash.update([0]);
    }
    hash.update(governance_revision.to_le_bytes());
    let digest = format!("{:x}", hash.finalize());
    format!("APR_{}", &digest[..40])
}

const fn is_content_proposal(kind: GovernanceProposalKind) -> bool {
    matches!(
        kind,
        GovernanceProposalKind::PersonaUpdate
            | GovernanceProposalKind::WorkModeUpdate
            | GovernanceProposalKind::CanvasReplace
    )
}

const fn override_adoption_allowed(kind: GovernanceProposalKind) -> bool {
    matches!(
        kind,
        GovernanceProposalKind::PersonaUpdate | GovernanceProposalKind::WorkModeUpdate
    )
}

fn require_reauth_purpose(
    actual: GovernanceReauthPurpose,
    expected: GovernanceReauthPurpose,
) -> Result<(), XingshiFormalError> {
    if actual == expected {
        Ok(())
    } else {
        Err(XingshiFormalError::new(
            XingshiFormalErrorKind::InvalidTransition,
        ))
    }
}

fn apply_command_from_proposal(proposal: &GovernanceProposalRecord) -> GovernanceApplyCommand {
    GovernanceApplyCommand {
        proposal_id: proposal.proposal_id.clone(),
        kind: proposal.kind,
        candidate_ref: proposal.candidate_ref.clone(),
        candidate_sha256: proposal.candidate_sha256.clone(),
        candidate_byte_length: proposal.candidate_byte_length,
        base_revision: proposal.base_revision.clone(),
        governance_revision: proposal.governance_revision,
    }
}

fn row_to_projection(row: &Row) -> Result<GovernanceGroupProjection, XingshiFormalError> {
    Ok(GovernanceGroupProjection {
        group_id: row.get("group_id"),
        group_name: row.get("display_name"),
        soft_prompt_description: row.get("soft_prompt_description"),
        group_revision: positive_u64(row.get::<_, i64>("group_revision"))?,
        governance_revision: positive_u64(row.get::<_, i64>("governance_revision"))?,
    })
}

fn decision_from_row(row: &Row) -> Result<GovernanceAuthorizationDecision, XingshiFormalError> {
    Ok(GovernanceAuthorizationDecision {
        allowed: row.get("allowed"),
        group_id: row.get("permission_group_id"),
        group_revision: positive_u64(row.get::<_, i64>("group_revision"))?,
        governance_revision: positive_u64(row.get::<_, i64>("governance_revision"))?,
    })
}

fn row_to_external_core(row: &Row) -> Result<ExternalCoreAdminRecord, XingshiFormalError> {
    let mut record = row_to_external_core_without_governance(row)?;
    record.governance_revision = positive_u64(row.get::<_, i64>("governance_revision"))?;
    Ok(record)
}

fn row_to_external_core_without_governance(
    row: &Row,
) -> Result<ExternalCoreAdminRecord, XingshiFormalError> {
    let status = match row.get::<_, String>("status").as_str() {
        "pending" => ExternalCoreAdminStatus::Pending,
        "active" => ExternalCoreAdminStatus::Active,
        "removed" => ExternalCoreAdminStatus::Removed,
        _ => return Err(integrity_error()),
    };
    let credential_state = match row.get::<_, String>("credential_state").as_str() {
        "ready" => GovernanceCredentialState::Ready,
        "locked" => GovernanceCredentialState::Locked,
        "revoked" => GovernanceCredentialState::Revoked,
        _ => return Err(integrity_error()),
    };
    Ok(ExternalCoreAdminRecord {
        identity_person_id: row
            .get::<_, Option<String>>("identity_person_id")
            .ok_or_else(integrity_error)?,
        person_id: row.get("person_id"),
        status,
        credential_state,
        credential_record_id: row.get("credential_record_id"),
        credential_revision: positive_u64(row.get::<_, i64>("credential_revision"))?,
        record_revision: positive_u64(row.get::<_, i64>("record_revision"))?,
        governance_revision: 1,
    })
}

fn validate_group_id(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() == 30
        && value.starts_with("PGR_")
        && value[4..].bytes().all(|byte| {
            matches!(byte, b'0'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'T' | b'V'..=b'Z')
        })
    {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn validate_person_id(value: &str) -> Result<(), XingshiFormalError> {
    if value.starts_with("PID_") {
        validate_identifier(value, 160)
    } else {
        Err(invalid_request())
    }
}

fn validate_credential_record_id(value: &str) -> Result<(), XingshiFormalError> {
    if value.len() == 37
        && value.starts_with("gcred")
        && value[5..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn validate_identifier(value: &str, max_len: usize) -> Result<(), XingshiFormalError> {
    if !value.is_empty()
        && value.len() <= max_len
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':' | b'/')
        })
    {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn governance_settings_page_bounds(
    limit: u32,
    offset: u64,
) -> Result<(i64, i64), XingshiFormalError> {
    if !(1..=100).contains(&limit) || offset > MAX_JAVASCRIPT_SAFE_INTEGER {
        return Err(invalid_request());
    }
    Ok((
        i64::from(limit),
        i64::try_from(offset).map_err(|_| invalid_request())?,
    ))
}

fn count_governance_rows(
    client: &mut impl GenericClient,
    statement: &str,
) -> Result<u64, XingshiFormalError> {
    let count = client
        .query_one(statement, &[])
        .map_err(storage)?
        .get::<_, i64>(0);
    u64::try_from(count)
        .ok()
        .filter(|count| *count <= MAX_JAVASCRIPT_SAFE_INTEGER)
        .ok_or_else(integrity_error)
}

fn require_page_offset(total: u64, offset: u64) -> Result<(), XingshiFormalError> {
    if (total == 0 && offset == 0) || (total > 0 && offset < total) {
        Ok(())
    } else {
        Err(invalid_request())
    }
}

fn positive_u64(value: i64) -> Result<u64, XingshiFormalError> {
    u64::try_from(value)
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(integrity_error)
}

fn invalid_request() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::InvalidRequest)
}

fn integrity_error() -> XingshiFormalError {
    XingshiFormalError::new(XingshiFormalErrorKind::StorageIntegrity)
}

fn storage(error: postgres::Error) -> XingshiFormalError {
    if error
        .as_db_error()
        .is_some_and(|error| *error.code() == postgres::error::SqlState::UNIQUE_VIOLATION)
    {
        XingshiFormalError::new(XingshiFormalErrorKind::Conflict)
    } else {
        XingshiFormalError::new(XingshiFormalErrorKind::StorageUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current_installation_fixture_native_principal(
        formal_person_id: &str,
        device_id: &str,
    ) -> String {
        let mut digest = Sha256::new();
        digest.update(b"yichen.native-device-principal.v1\0");
        digest.update(formal_person_id.as_bytes());
        digest.update(b"\0");
        digest.update(device_id.as_bytes());
        format!("{:x}", digest.finalize())
    }

    fn current_installation_person_fixture() -> (
        ReadCurrentInstallationPersonRequest,
        CurrentInstallationPersonSnapshot,
    ) {
        let formal_person_id = "a".repeat(64);
        let installation_native_principal_id =
            current_installation_fixture_native_principal(&formal_person_id, "installation-device");
        assert_ne!(formal_person_id, installation_native_principal_id);
        let request = ReadCurrentInstallationPersonRequest {
            workspace_id: "workspace-current-person".to_owned(),
            host_native_principal_id: installation_native_principal_id.clone(),
            exact_channel: Some(RuntimeIdentityResolveRequest {
                workspace_id: "workspace-current-person".to_owned(),
                ingress_domain: "external_channel".to_owned(),
                stable_endpoint: "yichen_framework:original-server".to_owned(),
                channel_account_id: formal_person_id,
            }),
        };
        let native_account_key = runtime_identity_account_key(
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            &request.host_native_principal_id,
        )
        .unwrap();
        let index = BTreeMap::from([(
            native_account_key.clone(),
            request.host_native_principal_id.clone(),
        )]);
        let profile = RuntimeRelationshipHit {
            record_id: "original-relationship-record".to_owned(),
            person_id: "PID_ORIGINAL_ROOT".to_owned(),
            objective_identity_attributes: BTreeMap::from([(
                "real_name".to_owned(),
                "Original profile".to_owned(),
            )]),
            channel_identities: crate::channel_identities::hydrate_channel_identities(
                BTreeMap::new(),
                &index,
            ),
            channel_identity_index: index,
            objective_relationships: vec![],
            subjective_relationships: vec![],
            subjective_affinity: 0,
            knowledge_and_experiences: vec![],
            long_term_summary: "Original relationship content".to_owned(),
            temporary_notes: None,
            person_relationships: vec![],
            permission_group_id: USER_GROUP_ID.to_owned(),
            occurred_week: "2026-W42".to_owned(),
            revision: 13,
        };
        let snapshot = CurrentInstallationPersonSnapshot {
            active_target: NativePrincipalBindingTarget {
                person_id: profile.person_id.clone(),
                relationship_revision: profile.revision,
                governance_revision: 29,
            },
            native_account_key,
            native_account_value: request.host_native_principal_id.clone(),
            native_record_id: profile.record_id.clone(),
            native_person_id: profile.person_id.clone(),
            core_identity_person_id: installation_native_principal_id.clone(),
            core_record_revision: 2,
            core_credential_revision: 1,
            read: CurrentInstallationPersonRead {
                root: InstallationRootBinding {
                    yichen_identity_id: installation_native_principal_id,
                    workspace_id: request.workspace_id.clone(),
                    person_id: profile.person_id.clone(),
                    governance_revision: 29,
                },
                group: GovernanceGroupProjection {
                    group_id: profile.permission_group_id.clone(),
                    group_name: "Current real group".to_owned(),
                    soft_prompt_description: "Original policy".to_owned(),
                    group_revision: 7,
                    governance_revision: 29,
                },
                profile,
            },
        };
        (request, snapshot)
    }

    #[test]
    fn current_installation_person_read_preserves_real_profile_and_current_group_without_alias() {
        let (request, snapshot) = current_installation_person_fixture();
        let original = snapshot.read.clone();
        assert_eq!(
            validate_read_current_installation_person_request(&request)
                .unwrap()
                .unwrap()
                .len(),
            1
        );
        validate_current_installation_person_snapshot(&request, &snapshot).unwrap();
        validate_current_installation_person_exact_lookup(
            &snapshot.read.profile,
            &RuntimeIdentityLookup::Unresolved,
        )
        .unwrap();
        assert_eq!(snapshot.read, original);
        assert_eq!(snapshot.read.profile.person_id, "PID_ORIGINAL_ROOT");
        assert_eq!(snapshot.read.root.yichen_identity_id, request.host_native_principal_id);
        assert_eq!(snapshot.read.group.group_id, USER_GROUP_ID);
        assert_eq!(snapshot.read.profile.channel_identity_index.len(), 1);
        let exact = request.exact_channel.as_ref().unwrap();
        assert_ne!(snapshot.read.root.yichen_identity_id, exact.channel_account_id);
        let external_key = runtime_identity_account_key(
            &exact.ingress_domain,
            &exact.stable_endpoint,
            &exact.channel_account_id,
        )
        .unwrap();
        assert!(!snapshot.read.profile.channel_identity_index.contains_key(&external_key));

        let mut enrolled_request = request.clone();
        enrolled_request.host_native_principal_id =
            current_installation_fixture_native_principal(&exact.channel_account_id, "enrolled-device");
        assert_ne!(enrolled_request.host_native_principal_id, request.host_native_principal_id);
        let mut enrolled_snapshot = snapshot.clone();
        enrolled_snapshot.native_account_key = runtime_identity_account_key(
            YICHEN_NATIVE_INGRESS_DOMAIN,
            BEICHEN_NATIVE_STABLE_ENDPOINT,
            &enrolled_request.host_native_principal_id,
        )
        .unwrap();
        enrolled_snapshot.native_account_value = enrolled_request.host_native_principal_id.clone();
        enrolled_snapshot.read.profile.channel_identity_index.insert(
            enrolled_snapshot.native_account_key.clone(),
            enrolled_request.host_native_principal_id.clone(),
        );
        enrolled_snapshot.read.profile.channel_identities =
            crate::channel_identities::hydrate_channel_identities(
                BTreeMap::new(),
                &enrolled_snapshot.read.profile.channel_identity_index,
            );
        validate_current_installation_person_snapshot(&enrolled_request, &enrolled_snapshot).unwrap();
        assert_eq!(enrolled_snapshot.read.root, snapshot.read.root);
        assert_eq!(enrolled_snapshot.core_identity_person_id, snapshot.core_identity_person_id);
    }

    #[test]
    fn current_installation_person_read_rejects_malformed_or_cross_workspace_requests() {
        let (request, _) = current_installation_person_fixture();
        for invalid in [String::new(), "A".repeat(64), "a".repeat(63), "PID_ROOT".to_owned()] {
            let mut changed = request.clone();
            changed.host_native_principal_id = invalid;
            assert_eq!(
                validate_read_current_installation_person_request(&changed).unwrap_err().kind(),
                XingshiFormalErrorKind::InvalidRequest
            );
        }
        let mut changed = request.clone();
        changed.exact_channel.as_mut().unwrap().workspace_id = "other-workspace".to_owned();
        assert!(validate_read_current_installation_person_request(&changed).is_err());
        changed = request.clone();
        changed.exact_channel.as_mut().unwrap().channel_account_id.clear();
        assert!(validate_read_current_installation_person_request(&changed).is_err());
        changed = request;
        changed.exact_channel = None;
        assert_eq!(validate_read_current_installation_person_request(&changed).unwrap(), None);
    }

    #[test]
    fn current_installation_person_read_rejects_different_workspace() {
        let (mut request, snapshot) = current_installation_person_fixture();
        request.workspace_id = "other-workspace".to_owned();
        assert_eq!(
            validate_current_installation_person_snapshot(&request, &snapshot)
                .unwrap_err()
                .kind(),
            XingshiFormalErrorKind::Conflict
        );
    }

    #[test]
    fn current_installation_person_read_rejects_inconsistent_root_profile_group_and_revisions() {
        let (request, snapshot) = current_installation_person_fixture();
        for change in [
            (|snapshot: &mut CurrentInstallationPersonSnapshot| {
                snapshot.read.root.yichen_identity_id = "invalid".to_owned();
            }) as fn(&mut CurrentInstallationPersonSnapshot),
            |snapshot| snapshot.read.profile.person_id = "PID_OTHER".to_owned(),
            |snapshot| snapshot.core_identity_person_id = "c".repeat(64),
            |snapshot| snapshot.core_record_revision = 0,
            |snapshot| snapshot.core_credential_revision = 0,
            |snapshot| snapshot.read.profile.record_id.clear(),
            |snapshot| snapshot.read.profile.permission_group_id = STRANGER_GROUP_ID.to_owned(),
            |snapshot| snapshot.read.group.group_id = "invalid".to_owned(),
            |snapshot| snapshot.read.group.group_revision = 0,
            |snapshot| snapshot.read.group.governance_revision += 1,
            |snapshot| snapshot.read.root.governance_revision = 0,
            |snapshot| snapshot.active_target.person_id = "PID_OTHER".to_owned(),
            |snapshot| snapshot.active_target.governance_revision += 1,
            |snapshot| snapshot.active_target.relationship_revision += 1,
            |snapshot| snapshot.read.profile.revision = 0,
        ] {
            let mut changed = snapshot.clone();
            change(&mut changed);
            assert_eq!(
                validate_current_installation_person_snapshot(&request, &changed)
                    .unwrap_err()
                    .kind(),
                XingshiFormalErrorKind::StorageIntegrity
            );
        }
    }

    #[test]
    fn current_installation_person_read_requires_exact_existing_native_binding_and_profile_index() {
        let (request, snapshot) = current_installation_person_fixture();
        for change in [
            (|snapshot: &mut CurrentInstallationPersonSnapshot| {
                snapshot.native_account_key = "account_other".to_owned();
            }) as fn(&mut CurrentInstallationPersonSnapshot),
            |snapshot| snapshot.native_account_value = "c".repeat(64),
            |snapshot| snapshot.native_record_id = "other-record".to_owned(),
            |snapshot| snapshot.native_person_id = "PID_OTHER".to_owned(),
            |snapshot| snapshot.read.profile.channel_identity_index.clear(),
        ] {
            let mut changed = snapshot.clone();
            change(&mut changed);
            assert_eq!(
                validate_current_installation_person_snapshot(&request, &changed)
                    .unwrap_err()
                    .kind(),
                XingshiFormalErrorKind::Conflict
            );
        }
    }

    #[test]
    fn current_installation_person_read_fails_closed_on_exact_conflict_or_inconsistent_profile() {
        let (_, snapshot) = current_installation_person_fixture();
        let profile = &snapshot.read.profile;
        let resolution = crate::RuntimeIdentityResolution {
            account_key: "original-exact-key".to_owned(),
            record_id: profile.record_id.clone(),
            person_id: profile.person_id.clone(),
            permission_group_id: profile.permission_group_id.clone(),
            revision: profile.revision,
            person_profile: Some(profile.clone()),
        };
        validate_current_installation_person_exact_lookup(
            profile,
            &RuntimeIdentityLookup::Resolved(resolution.clone()),
        )
        .unwrap();
        for change in [
            (|exact: &mut crate::RuntimeIdentityResolution| exact.person_id = "PID_OTHER".to_owned())
                as fn(&mut crate::RuntimeIdentityResolution),
            |exact| exact.record_id = "other-record".to_owned(),
        ] {
            let mut changed = resolution.clone();
            change(&mut changed);
            assert_eq!(
                validate_current_installation_person_exact_lookup(
                    profile,
                    &RuntimeIdentityLookup::Resolved(changed),
                )
                .unwrap_err()
                .kind(),
                XingshiFormalErrorKind::Conflict
            );
        }
        for change in [
            (|exact: &mut crate::RuntimeIdentityResolution| {
                exact.permission_group_id = STRANGER_GROUP_ID.to_owned();
            }) as fn(&mut crate::RuntimeIdentityResolution),
            |exact| exact.revision += 1,
            |exact| exact.person_profile = None,
            |exact| exact.person_profile.as_mut().unwrap().long_term_summary = "changed".to_owned(),
        ] {
            let mut changed = resolution.clone();
            change(&mut changed);
            assert_eq!(
                validate_current_installation_person_exact_lookup(
                    profile,
                    &RuntimeIdentityLookup::Resolved(changed),
                )
                .unwrap_err()
                .kind(),
                XingshiFormalErrorKind::StorageIntegrity
            );
        }
        assert_eq!(
            validate_current_installation_person_exact_lookup(
                profile,
                &RuntimeIdentityLookup::Conflict {
                    candidate_person_ids: vec![profile.person_id.clone(), "PID_OTHER".to_owned()],
                    revision: profile.revision,
                },
            )
            .unwrap_err()
            .kind(),
            XingshiFormalErrorKind::Conflict
        );
    }

    #[test]
    fn bootstrap_repair_accepts_only_generated_values_and_one_proven_binding_per_transition() {
        let request = BootstrapInstallationRootRequest {
            yichen_identity_id: "a".repeat(64),
            workspace_id: "workspace-test".to_owned(),
            person_id: "PID_TEST_ROOT".to_owned(),
            account_name: "account".to_owned(),
            display_name: "nickname".to_owned(),
            credential_record_id: format!("gcred{}", "b".repeat(32)),
            credential_revision: 1,
            expected_governance_revision: 1,
        };
        let reference = installation_bootstrap_ref(&request);
        let genesis = BootstrapIdentityHistoryState {
            record_id: request.person_id.clone(),
            person_id: request.person_id.clone(),
            revision: 100,
            created_at: 100,
            updated_at: 100,
            provenance: "system_bootstrap".to_owned(),
            bootstrap_ref: Some(reference.clone()),
            source_refs: vec![format!("system_bootstrap:{reference}")],
            objective: generated_bootstrap_objective_identity(&request),
            index: BTreeMap::from([(
                runtime_identity_account_key(
                    YICHEN_NATIVE_INGRESS_DOMAIN,
                    BEICHEN_NATIVE_STABLE_ENDPOINT,
                    &request.yichen_identity_id,
                )
                .unwrap(),
                request.yichen_identity_id.clone(),
            )]),
            permission_group: Some(CORE_ADMIN_GROUP_ID.to_owned()),
            origin_run: None,
            origin_step: None,
            origin_item: None,
        };
        assert!(genesis.matches_generated_origin(&request));
        let mut next = genesis.clone();
        let another = "c".repeat(64);
        next.index.insert(
            runtime_identity_account_key(
                YICHEN_NATIVE_INGRESS_DOMAIN,
                BEICHEN_NATIVE_STABLE_ENDPOINT,
                &another,
            )
            .unwrap(),
            another.clone(),
        );
        next.source_refs.push(native_binding_source_ref(
            &request.workspace_id,
            &request.person_id,
            &another,
            &request.person_id,
        ));
        next.revision = 101;
        next.updated_at = 101;
        assert!(verified_bootstrap_identity_transition(&request, &genesis, &next).unwrap());
        assert!(verified_bootstrap_identity_transition(&request, &next, &next).unwrap());
        let mut missing = next.clone();
        missing
            .index
            .insert("unproven".to_owned(), "extra".to_owned());
        assert!(!verified_bootstrap_identity_transition(&request, &genesis, &missing).unwrap());
        let mut manual = next.clone();
        manual
            .objective
            .insert("gender".to_owned(), "confirmed value".to_owned());
        assert!(!verified_bootstrap_identity_transition(&request, &genesis, &manual).unwrap());
        let mut formal = next;
        formal.origin_run = Some("run".to_owned());
        assert!(!formal.matches_generated_origin(&request));
    }

    #[test]
    fn settings_pages_accept_safe_offsets_without_a_ten_thousand_row_cap() {
        assert_eq!(
            governance_settings_page_bounds(100, 50_000).expect("valid page"),
            (100, 50_000)
        );
        assert!(governance_settings_page_bounds(0, 0).is_err());
        assert!(governance_settings_page_bounds(101, 0).is_err());
        assert!(governance_settings_page_bounds(20, 9_007_199_254_740_992).is_err());
        assert!(require_page_offset(50_000, 49_999).is_ok());
        assert!(require_page_offset(50_000, 50_000).is_err());
        assert!(require_page_offset(0, 0).is_ok());
    }

    #[test]
    fn migration_preserves_fresh_v1_and_adds_nullable_failure_receipts_v2() {
        let set = beichen_governance_migration_set().expect("governance migrations");
        assert_eq!(set.module().as_str(), "beichen.governance");
        assert_eq!(set.migrations().len(), 3);
        assert_eq!(
            set.migrations()[0],
            MigrationDefinition::new(1, BEICHEN_GOVERNANCE_SCHEMA_SQL).expect("original v1")
        );
        assert_eq!(
            BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION,
            set.migrations().last().expect("latest migration").version()
        );
        assert_eq!(BEICHEN_GOVERNANCE_DATABASE_MIGRATION_VERSION, 3);
        assert!(
            BEICHEN_GOVERNANCE_TOOL_APPROVAL_SQL
                .contains("tool_auto_approve boolean NOT NULL DEFAULT false")
        );
        assert!(!BEICHEN_GOVERNANCE_TOOL_APPROVAL_SQL.contains("SET beichen_core_enabled"));
        assert!(BEICHEN_GOVERNANCE_TOOL_APPROVAL_SQL.contains("'set_tool_auto_approve'"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("failure_code"));
        assert!(BEICHEN_GOVERNANCE_APPLY_FAILURE_SQL.contains("ADD COLUMN failure_code text"));
        assert!(BEICHEN_GOVERNANCE_APPLY_FAILURE_SQL.contains("failure_code IS NULL"));
        assert!(!BEICHEN_GOVERNANCE_APPLY_FAILURE_SQL.contains("UPDATE "));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("governance_state"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("governance_proposals"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("installation_root_binding"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("governance_override_events"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("reason text"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("backup_change_ledger"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("governance_backup_change"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("incremental_backup_cursors"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("identity_person_id"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("target_identity_person_id"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("protect_governance_proposal_binding"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("removal_destination_group_id"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("permission_groups_core_permissions_check"));
        assert!(
            BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("permission_groups_stranger_permissions_check")
        );
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("person_group_membership"));
        assert!(BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("'pending', 'active', 'removed'"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("communication_proactive_send"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("ALTER TABLE"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("ADD COLUMN"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("DROP TRIGGER"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("password"));
        assert!(!BEICHEN_GOVERNANCE_SCHEMA_SQL.contains("verifier"));

        let relationship_schema = include_str!("fresh_schema.sql");
        assert!(relationship_schema.contains(&format!(
            "permission_group_id text DEFAULT '{STRANGER_GROUP_ID}'::text NOT NULL"
        )));
        assert!(!relationship_schema.contains("permission_group_id text DEFAULT 'unassigned'"));
    }

    #[test]
    fn apply_failure_codes_are_safe_and_never_attached_to_success() {
        for code in [
            "beichen.governance.persona.base_revision_mismatch",
            "beichen.governance.active_work_mode_delete_forbidden",
            "beichen.governance.persona.active_work_modes_change_forbidden",
            "beichen.governance.persona.capability_switch_change_forbidden",
            "beichen.governance.candidate_integrity_mismatch",
            "beichen.governance.content_apply_unavailable",
            "beichen.governance.persona_fence_release_failed",
            "beichen.governance.content_apply_failed",
        ] {
            assert!(validate_apply_failure_code(false, Some(code)).is_ok());
            assert!(validate_apply_failure_code(true, Some(code)).is_err());
            assert!(BEICHEN_GOVERNANCE_APPLY_FAILURE_SQL.contains(&format!("'{code}'")));
        }
        for code in ["", "unknown", "private exception /path?password=secret"] {
            assert!(validate_apply_failure_code(false, Some(code)).is_err());
        }
        assert!(validate_apply_failure_code(false, None).is_ok());
        assert!(validate_apply_failure_code(true, None).is_ok());
    }

    #[test]
    fn legacy_apply_receipt_without_failure_code_stays_unknown() {
        let record: GovernanceApplyReceiptRecord = serde_json::from_value(json!({
            "proposal_id": "GVP_legacy",
            "receipt_id": "GAR_legacy",
            "candidate_sha256": "a".repeat(64),
            "governance_revision": 1,
            "applied": false,
            "owner_receipt_sha256": "b".repeat(64)
        }))
        .expect("legacy receipt");
        assert_eq!(record.failure_code, None);
        assert!(!record.applied);
    }

    #[test]
    fn hard_permission_contract_excludes_beichen_owned_outbound_sending() {
        let values = [
            HardPermission::GroupPolicyManage,
            HardPermission::GroupMembershipAssign,
            HardPermission::MemoryPrivilegedMaintain,
            HardPermission::ConnectorManage,
            HardPermission::RestrictedDataAccess,
            HardPermission::AutomationManage,
            HardPermission::WorkspaceWrite,
            HardPermission::ProcessControl,
            HardPermission::ExternalPublish,
            HardPermission::ThreadCrossControl,
            HardPermission::SystemMaintenance,
            HardPermission::SystemSettings,
        ];
        assert_eq!(values.len(), 12);
        assert_eq!(HardPermission::ALL.len(), 12);
        assert_eq!(HardPermission::ASSIGNABLE.len(), 11);
        assert!(HardPermission::ALL.contains(&HardPermission::MemoryPrivilegedMaintain));
        assert!(!HardPermission::ASSIGNABLE.contains(&HardPermission::MemoryPrivilegedMaintain));
        assert!(
            "communication.proactive_send"
                .parse::<HardPermission>()
                .is_err()
        );
        for permission in values {
            assert_eq!(
                permission
                    .as_contract_str()
                    .parse::<HardPermission>()
                    .expect("known permission"),
                permission
            );
        }
        assert!("system.root".parse::<HardPermission>().is_err());
    }

    #[test]
    fn non_core_group_permission_sets_reject_formal_memory_maintenance() {
        let mut permissions = BTreeSet::new();
        permissions.insert(HardPermission::WorkspaceWrite);
        assert!(require_assignable_permissions(&permissions).is_ok());
        permissions.insert(HardPermission::MemoryPrivilegedMaintain);
        assert!(require_assignable_permissions(&permissions).is_err());
    }

    #[test]
    fn fixed_group_identifiers_validate_without_role_aliases() {
        validate_group_id(CORE_ADMIN_GROUP_ID).expect("core group");
        validate_group_id(STRANGER_GROUP_ID).expect("stranger group");
        assert!(validate_group_id("core_admin").is_err());
        assert!(validate_group_id("PGR_0000000000000000000000000I").is_err());
    }

    #[test]
    fn custom_group_identifiers_use_os_random_128_bit_crockford_values() {
        let mut identifiers = BTreeSet::new();
        for _ in 0..64 {
            let identifier = new_permission_group_id().expect("OS random group ID");
            validate_group_id(&identifier).expect("generated group ID");
            assert!(identifiers.insert(identifier));
        }
    }

    #[test]
    fn person_identifiers_use_the_same_non_reusable_opaque_shape() {
        let mut identifiers = BTreeSet::new();
        for _ in 0..64 {
            let identifier = new_person_id().expect("OS random person ID");
            validate_person_id(&identifier).expect("generated person ID");
            assert_eq!(identifier.len(), 30);
            assert!(identifiers.insert(identifier));
        }
    }

    #[test]
    fn finite_vote_rules_match_the_approved_thresholds() {
        assert_eq!(
            proposal_rule(GovernanceProposalKind::AddExternalCoreAdmin, 4).expect("add rule"),
            (GovernanceVoteRule::Unanimous, Some(4))
        );
        assert_eq!(
            proposal_rule(GovernanceProposalKind::PersonaUpdate, 3).expect("persona rule"),
            (GovernanceVoteRule::StrictTwoThirds, Some(3))
        );
        assert_eq!(
            proposal_rule(GovernanceProposalKind::WorkModeUpdate, 4).expect("work-mode rule"),
            (GovernanceVoteRule::StrictTwoThirds, Some(3))
        );
        assert!(proposal_rule(GovernanceProposalKind::CanvasReplace, 4).is_err());
        assert!(proposal_rule(GovernanceProposalKind::BeichenCoreSwitch, 4).is_err());
    }

    #[test]
    fn password_override_is_limited_to_persona_and_work_mode() {
        assert!(override_adoption_allowed(
            GovernanceProposalKind::PersonaUpdate
        ));
        assert!(override_adoption_allowed(
            GovernanceProposalKind::WorkModeUpdate
        ));
        for kind in [
            GovernanceProposalKind::AddExternalCoreAdmin,
            GovernanceProposalKind::RemoveExternalCoreAdmin,
            GovernanceProposalKind::CanvasReplace,
            GovernanceProposalKind::BeichenCoreSwitch,
        ] {
            assert!(!override_adoption_allowed(kind));
        }
    }

    #[test]
    fn vote_and_override_receipts_cannot_cross_purposes() {
        assert!(
            require_reauth_purpose(GovernanceReauthPurpose::Vote, GovernanceReauthPurpose::Vote)
                .is_ok()
        );
        assert!(
            require_reauth_purpose(
                GovernanceReauthPurpose::Vote,
                GovernanceReauthPurpose::OverrideContentAdopt
            )
            .is_err()
        );
        assert!(
            require_reauth_purpose(
                GovernanceReauthPurpose::OverrideContentAdopt,
                GovernanceReauthPurpose::Vote
            )
            .is_err()
        );
    }

    #[test]
    fn pending_core_is_neither_voter_nor_receipt_eligible() {
        let record = ExternalCoreAdminRecord {
            identity_person_id: "a".repeat(64),
            person_id: "PID_PENDING".to_owned(),
            status: ExternalCoreAdminStatus::Pending,
            credential_state: GovernanceCredentialState::Ready,
            credential_record_id: format!("gcred{}", "b".repeat(32)),
            credential_revision: 1,
            record_revision: 1,
            governance_revision: 1,
        };
        assert!(!record.snapshot_eligible());
        assert!(!record.may_cast_vote());
        assert!(!snapshot_eligible_status("pending").expect("known status"));
        let mut active = record;
        active.status = ExternalCoreAdminStatus::Active;
        assert!(active.snapshot_eligible());
        assert!(active.may_cast_vote());
        active.credential_state = GovernanceCredentialState::Locked;
        assert!(active.snapshot_eligible());
        assert!(!active.may_cast_vote());
    }

    #[test]
    fn proposal_targets_and_removal_destination_are_finite() {
        let base = CreateGovernanceProposalRequest {
            kind: GovernanceProposalKind::RemoveExternalCoreAdmin,
            reason: "remove obsolete administrator".to_owned(),
            candidate_ref: "governance/candidates/remove.json".to_owned(),
            candidate_sha256: "c".repeat(64),
            candidate_byte_length: 128,
            base_revision: "relationship:7".to_owned(),
            target_person_id: Some("PID_TARGET".to_owned()),
            target_identity_person_id: None,
            desired_beichen_core_enabled: None,
            removal_destination_group_id: Some(USER_GROUP_ID.to_owned()),
            requested_by_person_id: None,
        };
        validate_proposal_request(&base).expect("finite removal draft");
        let mut invalid = base.clone();
        invalid.removal_destination_group_id = Some(CORE_ADMIN_GROUP_ID.to_owned());
        assert!(validate_proposal_request(&invalid).is_err());
        invalid = base;
        invalid.desired_beichen_core_enabled = Some(true);
        assert!(validate_proposal_request(&invalid).is_err());

        let add = CreateGovernanceProposalRequest {
            kind: GovernanceProposalKind::AddExternalCoreAdmin,
            reason: "add verified administrator".to_owned(),
            candidate_ref: "governance/candidates/add.json".to_owned(),
            candidate_sha256: "e".repeat(64),
            candidate_byte_length: 128,
            base_revision: "relationship:8".to_owned(),
            target_person_id: Some("PID_TARGET".to_owned()),
            target_identity_person_id: None,
            desired_beichen_core_enabled: None,
            removal_destination_group_id: None,
            requested_by_person_id: None,
        };
        validate_proposal_request(&add).expect("host resolves target identity");
        let mut missing_identity = add.clone();
        missing_identity.target_identity_person_id = Some("f".repeat(64));
        assert!(validate_proposal_request(&missing_identity).is_err());
    }

    #[test]
    fn canvas_waits_for_all_voters_and_requires_yes_majority() {
        let mut proposal = proposal_fixture(GovernanceVoteRule::AllVotersMajority, None, 4);
        proposal.votes = vec![
            vote("PID_1", GovernanceVoteDecision::Yes),
            vote("PID_2", GovernanceVoteDecision::No),
            vote("PID_3", GovernanceVoteDecision::No),
        ];
        assert_eq!(decision_state(&proposal).expect("decision"), None);
        proposal
            .votes
            .push(vote("PID_4", GovernanceVoteDecision::Yes));
        assert_eq!(
            decision_state(&proposal).expect("tie after all voters"),
            Some(GovernanceProposalState::Rejected)
        );
        proposal.votes = vec![
            vote("PID_1", GovernanceVoteDecision::Yes),
            vote("PID_2", GovernanceVoteDecision::Yes),
            vote("PID_3", GovernanceVoteDecision::Yes),
        ];
        assert_eq!(decision_state(&proposal).expect("still open"), None);
        proposal
            .votes
            .push(vote("PID_4", GovernanceVoteDecision::No));
        assert_eq!(
            decision_state(&proposal).expect("approved"),
            Some(GovernanceProposalState::Approved)
        );
    }

    fn proposal_fixture(
        vote_rule: GovernanceVoteRule,
        required_approvals: Option<u32>,
        voter_count: usize,
    ) -> GovernanceProposalRecord {
        GovernanceProposalRecord {
            proposal_id: "GVP_fixture".to_owned(),
            kind: GovernanceProposalKind::CanvasReplace,
            target_person_id: None,
            target_identity_person_id: None,
            desired_beichen_core_enabled: None,
            removal_destination_group_id: None,
            reason: "fixture".to_owned(),
            candidate_ref: "candidate.json".to_owned(),
            candidate_sha256: "d".repeat(64),
            candidate_byte_length: 1,
            base_revision: "1".to_owned(),
            governance_revision: 1,
            vote_rule,
            required_approvals,
            state: GovernanceProposalState::Pending,
            created_at_unix_ms: 1,
            deadline_at_unix_ms: 2,
            voters: (0..voter_count)
                .map(|index| GovernanceVoterSnapshot {
                    principal_kind: "person".to_owned(),
                    principal_id: format!("PID_{index}"),
                    ordinal: index as u32,
                })
                .collect(),
            votes: Vec::new(),
        }
    }

    fn vote(person_id: &str, decision: GovernanceVoteDecision) -> GovernanceVoteRecord {
        GovernanceVoteRecord {
            principal_kind: "person".to_owned(),
            principal_id: person_id.to_owned(),
            decision,
            cast_at_unix_ms: 1,
            reauth_receipt_id: None,
        }
    }
}
