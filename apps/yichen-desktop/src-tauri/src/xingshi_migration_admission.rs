use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::auth::AuthenticatedInterconnectScope;
use crate::xingshi_migration_package::PackageBudget;

pub(crate) const MIGRATION_REQUEST_SOURCE: &str = "beichen.xingshi.migration.request";
const MAX_OPERATIONS: usize = 256;
const REQUEST_LIFETIME_MS: u64 = 3_600_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MigrationHostScope {
    pub owner_id: String,
    pub principal_id: String,
    pub workspace_id: String,
    pub desktop_session_id: String,
    pub desktop_worker_generation: u64,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MigrationRuntimeBinding {
    pub owner_id: String,
    pub identity_epoch: u64,
    pub worker_generation: u64,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MigrationTaskRequest {
    pub schema_version: u8,
    pub operation_id: String,
    pub request_id: String,
    pub kind: &'static str,
    pub actor_id: String,
    pub workspace_id: String,
    pub captured_scope_sha256: String,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub budget: PackageBudget,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MigrationOperationPhase {
    Registered,
    Drafting,
    Sealing,
    Exported,
    AwaitingConfirmation,
    Importing,
    Completed,
    Uncertain,
    Failed,
}

impl MigrationOperationPhase {
    pub(crate) fn permits_tool(self, read_only: bool) -> bool {
        !matches!(self, Self::Registered | Self::Failed | Self::Uncertain)
            && (read_only || self == Self::Drafting)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct MigrationCapturedScope {
    identity_epoch: String,
    owner_person_id: String,
    native_principal_id: String,
    device_id: String,
    personal_workspace_id: String,
    identity_public_key: String,
    beichen_identity_epoch: u64,
    host: MigrationHostScope,
}

impl MigrationCapturedScope {
    pub fn capture(
        identity: &AuthenticatedInterconnectScope,
        runtime: MigrationRuntimeBinding,
    ) -> Result<Self, &'static str> {
        if runtime.owner_id != identity.native.owner_person_id
            || runtime.identity_epoch == 0
            || runtime.worker_generation == 0
        {
            return Err("xingshi.migration.scope_mismatch");
        }
        Ok(Self {
            identity_epoch: identity.epoch.clone(),
            owner_person_id: identity.native.owner_person_id.clone(),
            native_principal_id: identity.native.native_principal_id.clone(),
            device_id: identity.native.device_id.clone(),
            personal_workspace_id: identity.native.personal_workspace_id.clone(),
            identity_public_key: identity.identity_public_key.clone(),
            beichen_identity_epoch: runtime.identity_epoch,
            host: MigrationHostScope {
                owner_id: identity.native.owner_person_id.clone(),
                principal_id: identity.native.native_principal_id.clone(),
                workspace_id: identity.native.personal_workspace_id.clone(),
                desktop_session_id: String::new(),
                desktop_worker_generation: runtime.worker_generation,
            },
        })
    }

    fn digest(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"yichen.xingshi.migration.scope.v1\0");
        // Length-prefixed fixed field order, independent of JSON/map ordering.
        for value in [
            &self.identity_epoch,
            &self.owner_person_id,
            &self.native_principal_id,
            &self.device_id,
            &self.personal_workspace_id,
            &self.identity_public_key,
            &self.host.desktop_session_id,
        ] {
            digest.update((value.len() as u64).to_le_bytes());
            digest.update(value.as_bytes());
        }
        digest.update(self.host.desktop_worker_generation.to_le_bytes());
        digest.update(self.beichen_identity_epoch.to_le_bytes());
        hex::encode(digest.finalize())
    }

    pub fn host(&self) -> &MigrationHostScope {
        &self.host
    }

    fn same_runtime(&self, current: &Self) -> bool {
        self.identity_epoch == current.identity_epoch
            && self.owner_person_id == current.owner_person_id
            && self.native_principal_id == current.native_principal_id
            && self.device_id == current.device_id
            && self.personal_workspace_id == current.personal_workspace_id
            && self.identity_public_key == current.identity_public_key
            && self.beichen_identity_epoch == current.beichen_identity_epoch
            && self.host.owner_id == current.host.owner_id
            && self.host.principal_id == current.host.principal_id
            && self.host.workspace_id == current.host.workspace_id
            && self.host.desktop_worker_generation == current.host.desktop_worker_generation
    }
}

#[derive(Clone)]
pub(crate) struct RegisteredMigrationOperation {
    pub request: MigrationTaskRequest,
    captured_scope: MigrationCapturedScope,
    pub phase: MigrationOperationPhase,
    pub revision: u64,
    pub run_id: Option<String>,
    pub error_code: Option<&'static str>,
}

impl RegisteredMigrationOperation {
    pub fn host_scope(&self) -> &MigrationHostScope {
        self.captured_scope.host()
    }

    pub fn validate_ingress(
        &self,
        event_id: &str,
        source_adapter: &str,
        source_instance_id: &str,
        actor_external_id: &str,
        session_id: &str,
        current: &MigrationCapturedScope,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        self.check_scope(current, now_ms)?;
        if source_adapter != "beichen_internal"
            || source_instance_id != MIGRATION_REQUEST_SOURCE
            || actor_external_id != MIGRATION_REQUEST_SOURCE
            || event_id != format!("evt_{}", self.request.request_id)
            || session_id != format!("xingshi-migration:{}", self.request.operation_id)
        {
            return Err("xingshi.migration.request_unbound");
        }
        if self.phase == MigrationOperationPhase::Failed {
            return Err("xingshi.migration.operation_failed");
        }
        Ok(())
    }

    pub fn bind_run(
        &mut self,
        run_id: &str,
        current: &MigrationCapturedScope,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        self.check_scope(current, now_ms)?;
        if run_id.is_empty() || run_id.len() > 160 || run_id.chars().any(char::is_control) {
            return Err("xingshi.migration.request_invalid");
        }
        if let Some(existing) = &self.run_id {
            return if existing == run_id {
                Ok(())
            } else {
                Err("xingshi.migration.run_conflict")
            };
        }
        if self.phase != MigrationOperationPhase::Registered {
            return Err("xingshi.migration.stage_changed");
        }
        self.run_id = Some(run_id.to_owned());
        self.phase = MigrationOperationPhase::Drafting;
        self.revision += 1;
        Ok(())
    }

    pub fn authorize_tool(
        &self,
        run_id: &str,
        current: &MigrationCapturedScope,
        now_ms: u64,
        read_only: bool,
    ) -> Result<(), &'static str> {
        self.check_scope(current, now_ms)?;
        if self.run_id.as_deref() != Some(run_id) {
            return Err("xingshi.migration.run_unbound");
        }
        if !self.phase.permits_tool(read_only) {
            return Err("xingshi.migration.stage_changed");
        }
        Ok(())
    }

    pub fn freeze_draft(
        &mut self,
        expected_revision: u64,
        run_id: &str,
        current: &MigrationCapturedScope,
        now_ms: u64,
    ) -> Result<u64, &'static str> {
        self.authorize_tool(run_id, current, now_ms, false)?;
        if self.revision != expected_revision {
            return Err("xingshi.migration.inventory_changed");
        }
        self.phase = MigrationOperationPhase::Sealing;
        self.revision += 1;
        Ok(self.revision)
    }

    pub fn check_scope(
        &self,
        current: &MigrationCapturedScope,
        now_ms: u64,
    ) -> Result<(), &'static str> {
        if !self.captured_scope.same_runtime(current) {
            return Err("xingshi.migration.scope_changed");
        }
        if now_ms < self.request.created_at_unix_ms || now_ms >= self.request.expires_at_unix_ms {
            return Err("xingshi.migration.operation_expired");
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct MigrationOperationRegistry {
    pub operations: BTreeMap<String, RegisteredMigrationOperation>,
    click_keys: BTreeMap<String, String>,
    events: BTreeMap<String, String>,
}

impl MigrationOperationRegistry {
    pub fn register(
        &mut self,
        click_key: &str,
        mut captured_scope: MigrationCapturedScope,
        budget: PackageBudget,
        now_ms: u64,
    ) -> Result<MigrationTaskRequest, &'static str> {
        self.register_kind(click_key,captured_scope,budget,now_ms,"export")
    }

    pub fn register_kind(
        &mut self, click_key: &str, mut captured_scope: MigrationCapturedScope,
        budget: PackageBudget, now_ms: u64, kind: &'static str,
    ) -> Result<MigrationTaskRequest, &'static str> {
        if !matches!(kind,"export"|"import") { return Err("xingshi.migration.request_invalid"); }
        budget.validate()?;
        if click_key.is_empty()
            || click_key.len() > 160
            || !click_key
                .bytes()
                .all(|value| value.is_ascii_alphanumeric() || value == b'-')
            || now_ms == 0
        {
            return Err("xingshi.migration.request_invalid");
        }
        if let Some(operation_id) = self.click_keys.get(click_key) {
            let existing = self
                .operations
                .get(operation_id)
                .ok_or("xingshi.migration.state_invalid")?;
            if !existing.captured_scope.same_runtime(&captured_scope)
                || existing.request.budget != budget
                || existing.request.kind != kind
            {
                return Err("xingshi.migration.request_conflict");
            }
            return Ok(existing.request.clone());
        }
        if self.operations.len() >= MAX_OPERATIONS {
            return Err("xingshi.migration.operation_capacity");
        }
        let operation_id = random_id()?;
        // Hub's EventId contract is evt_ plus 128 bits, independently minted
        // from the 256-bit operation identity.
        let request_id = random_id()?[..32].to_owned();
        captured_scope.host.desktop_session_id = format!("xingshi-migration:{operation_id}");
        let request = MigrationTaskRequest {
            schema_version: 1,
            operation_id: operation_id.clone(),
            request_id: request_id.clone(),
            kind,
            actor_id: captured_scope.owner_person_id.clone(),
            workspace_id: captured_scope.personal_workspace_id.clone(),
            captured_scope_sha256: captured_scope.digest(),
            created_at_unix_ms: now_ms,
            expires_at_unix_ms: now_ms
                .checked_add(REQUEST_LIFETIME_MS)
                .ok_or("xingshi.migration.request_invalid")?,
            budget,
        };
        self.operations.insert(
            operation_id.clone(),
            RegisteredMigrationOperation {
                request: request.clone(),
                captured_scope,
                phase: MigrationOperationPhase::Registered,
                revision: 1,
                run_id: None,
                error_code: None,
            },
        );
        self.events
            .insert(format!("evt_{request_id}"), operation_id.clone());
        self.click_keys.insert(click_key.to_owned(), operation_id);
        Ok(request)
    }

    pub fn by_event_mut(
        &mut self,
        event_id: &str,
    ) -> Result<&mut RegisteredMigrationOperation, &'static str> {
        let operation_id = self
            .events
            .get(event_id)
            .ok_or("xingshi.migration.request_unregistered")?;
        self.operations
            .get_mut(operation_id)
            .ok_or("xingshi.migration.state_invalid")
    }
}

fn random_id() -> Result<String, &'static str> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "xingshi.migration.entropy_unavailable")?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> MigrationCapturedScope {
        MigrationCapturedScope {
            identity_epoch: "formal-epoch-1".to_owned(),
            owner_person_id: "person-1".to_owned(),
            native_principal_id: "principal-1".to_owned(),
            device_id: "device-1".to_owned(),
            personal_workspace_id: "workspace-1".to_owned(),
            identity_public_key: "root-public-1".to_owned(),
            beichen_identity_epoch: 1,
            host: MigrationHostScope {
                owner_id: "person-1".to_owned(),
                principal_id: "principal-1".to_owned(),
                workspace_id: "workspace-1".to_owned(),
                desktop_session_id: String::new(),
                desktop_worker_generation: 1,
            },
        }
    }

    fn budget() -> PackageBudget {
        PackageBudget {
            archive_bytes: 8_388_608,
            material_bytes: 4_194_304,
            materials: 64,
            inventory_bytes: 65_536,
            guide_bytes: 65_536,
        }
    }

    #[test]
    fn registered_request_binds_one_actual_run_and_freezes_one_revision() {
        let current = scope();
        let mut registry = MigrationOperationRegistry::default();
        let request = registry
            .register("click-1", current.clone(), budget(), 1_000)
            .unwrap();
        let retry = registry
            .register("click-1", current.clone(), budget(), 1_001)
            .unwrap();
        assert!(request == retry);
        assert_eq!(registry.operations.len(), 1);
        let event_id = format!("evt_{}", request.request_id);
        let operation = registry.by_event_mut(&event_id).unwrap();
        let session = operation.host_scope().desktop_session_id.clone();
        assert_eq!(
            operation.validate_ingress(
                &event_id,
                "beichen_internal",
                MIGRATION_REQUEST_SOURCE,
                MIGRATION_REQUEST_SOURCE,
                &session,
                &current,
                1_001,
            ),
            Ok(())
        );
        assert_eq!(
            operation.authorize_tool("run-1", &current, 1_001, false),
            Err("xingshi.migration.run_unbound")
        );
        operation.bind_run("run-1", &current, 1_001).unwrap();
        operation.bind_run("run-1", &current, 1_002).unwrap();
        assert_eq!(operation.revision, 2);
        assert_eq!(
            operation.bind_run("run-2", &current, 1_002),
            Err("xingshi.migration.run_conflict")
        );
        assert_eq!(
            operation.freeze_draft(1, "run-1", &current, 1_002),
            Err("xingshi.migration.inventory_changed")
        );
        assert_eq!(operation.freeze_draft(2, "run-1", &current, 1_002), Ok(3));
        assert_eq!(
            operation.authorize_tool("run-1", &current, 1_002, false),
            Err("xingshi.migration.stage_changed")
        );
        assert_eq!(
            operation.authorize_tool("run-1", &current, 1_002, true),
            Ok(())
        );
        assert_eq!(
            operation.freeze_draft(3, "run-1", &current, 1_002),
            Err("xingshi.migration.stage_changed")
        );
    }

    #[test]
    fn copied_request_metadata_cannot_change_owner_worker_or_internal_session() {
        let current = scope();
        let mut registry = MigrationOperationRegistry::default();
        let request = registry
            .register("click-1", current.clone(), budget(), 1_000)
            .unwrap();
        let event_id = format!("evt_{}", request.request_id);
        let operation = registry.by_event_mut(&event_id).unwrap();
        let session = operation.host_scope().desktop_session_id.clone();
        assert_eq!(
            operation.validate_ingress(
                &event_id,
                "beichen_internal",
                MIGRATION_REQUEST_SOURCE,
                MIGRATION_REQUEST_SOURCE,
                "copied-internal-session",
                &current,
                1_001,
            ),
            Err("xingshi.migration.request_unbound")
        );
        for field in 0..4 {
            let mut changed = current.clone();
            match field {
                0 => changed.owner_person_id = "remote-person-with-same-name".to_owned(),
                1 => changed.identity_epoch = "formal-epoch-2".to_owned(),
                2 => changed.host.desktop_worker_generation += 1,
                _ => changed.beichen_identity_epoch += 1,
            }
            assert_eq!(
                operation.validate_ingress(
                    &event_id,
                    "beichen_internal",
                    MIGRATION_REQUEST_SOURCE,
                    MIGRATION_REQUEST_SOURCE,
                    &session,
                    &changed,
                    1_001,
                ),
                Err("xingshi.migration.scope_changed")
            );
            assert_eq!(
                operation.bind_run("run-1", &changed, 1_001),
                Err("xingshi.migration.scope_changed")
            );
        }
        assert_eq!(
            operation.bind_run("run-1", &current, request.expires_at_unix_ms),
            Err("xingshi.migration.operation_expired")
        );
        assert_eq!(
            registry.by_event_mut("evt_unregistered").err(),
            Some("xingshi.migration.request_unregistered")
        );
    }
}
