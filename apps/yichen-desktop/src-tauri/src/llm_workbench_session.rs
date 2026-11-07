use crate::auth::AuthenticatedInterconnectScope;
use yichen_managed_sidecar::{
    ManagedSidecarEndedProof, ManagedSidecarInterruptedProof, ManagedSidecarRuntimeSubscription,
    ManagedSidecarRuntimeWitness,
};

pub(crate) const INTERRUPTED: &str = "llm.workbench.task_interrupted_by_restart";

#[cfg(all(test, windows))]
#[path = "llm_workbench_session_test_support.rs"]
pub(crate) mod test_support;

#[derive(Clone, PartialEq, Eq)]
struct NativeSessionOwner {
    epoch: String,
    person_id: String,
    workspace_id: String,
    principal_id: String,
    device_id: String,
}

impl From<&AuthenticatedInterconnectScope> for NativeSessionOwner {
    fn from(scope: &AuthenticatedInterconnectScope) -> Self {
        Self {
            epoch: scope.epoch.clone(),
            person_id: scope.native.owner_person_id.clone(),
            workspace_id: scope.native.personal_workspace_id.clone(),
            principal_id: scope.native.native_principal_id.clone(),
            device_id: scope.native.device_id.clone(),
        }
    }
}

/// Process-local provenance from the existing native manager, never a browser
/// permission, persisted task, resume token or proof of zero effect.
#[derive(Clone)]
pub(crate) struct NativeWorkbenchSession {
    owner: NativeSessionOwner,
    runtime_instance_ref: String,
    witness: ManagedSidecarRuntimeWitness,
}

impl NativeWorkbenchSession {
    pub(super) fn from_active(
        scope: &AuthenticatedInterconnectScope,
        runtime_instance_ref: String,
        witness: ManagedSidecarRuntimeWitness,
    ) -> Self {
        Self {
            owner: scope.into(),
            runtime_instance_ref,
            witness,
        }
    }
    pub(crate) fn runtime_instance_ref(&self) -> &str {
        &self.runtime_instance_ref
    }
    pub(crate) fn matches_owner(&self, scope: &AuthenticatedInterconnectScope) -> bool {
        self.owner == NativeSessionOwner::from(scope)
    }
    pub(crate) fn require_current(&self) -> Result<(), &'static str> {
        if self.witness.is_current() {
            Ok(())
        } else {
            Err(INTERRUPTED)
        }
    }
    pub(crate) fn interruption_proof(&self) -> Option<NativeWorkbenchInterruptionProof> {
        self.witness
            .interruption_proof()
            .map(|observation| NativeWorkbenchInterruptionProof {
                session: self.clone(),
                observation,
            })
    }
    pub(crate) fn ended_proof(&self) -> Option<NativeWorkbenchEndedProof> {
        self.witness
            .ended_proof()
            .map(|observation| NativeWorkbenchEndedProof {
                session: self.clone(),
                observation,
            })
    }
    pub(crate) fn subscribe_invalidation(
        &self,
        observer: impl Fn() + Send + Sync + 'static,
    ) -> ManagedSidecarRuntimeSubscription {
        self.witness.subscribe_invalidation(observer)
    }
}

#[derive(Clone)]
pub(crate) struct NativeWorkbenchInterruptionProof {
    session: NativeWorkbenchSession,
    observation: ManagedSidecarInterruptedProof,
}
impl NativeWorkbenchInterruptionProof {
    pub(crate) fn matches(
        &self,
        person_id: &str,
        workspace_id: &str,
        runtime_instance_ref: &str,
    ) -> bool {
        self.observation.matches(&self.session.witness)
            && self.session.owner.person_id == person_id
            && self.session.owner.workspace_id == workspace_id
            && self.session.runtime_instance_ref == runtime_instance_ref
    }
}

#[derive(Clone)]
pub(crate) struct NativeWorkbenchEndedProof {
    session: NativeWorkbenchSession,
    observation: ManagedSidecarEndedProof,
}
impl NativeWorkbenchEndedProof {
    pub(crate) fn matches(
        &self,
        person_id: &str,
        workspace_id: &str,
        runtime_instance_ref: &str,
    ) -> bool {
        self.observation.matches(&self.session.witness)
            && self.session.owner.person_id == person_id
            && self.session.owner.workspace_id == workspace_id
            && self.session.runtime_instance_ref == runtime_instance_ref
    }
}
