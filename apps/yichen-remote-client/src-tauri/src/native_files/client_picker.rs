use std::path::PathBuf;

use sha2::{Digest, Sha256};
use yichen_contracts::{RemoteAuthenticatedSession, RemoteAuthenticatedSessionKind, TransferActor};
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, state::{NativeWork, Scope}};

use super::{choices::ChoiceScope, picker::PickAdmission, picker_contract::{FileChoice, FilePickPurpose}, platform::NativeFileConfig};

/// Rust-only owned call token. Neither paths nor scope credentials deserialize
/// into it. Both slots survive until the real dialog/native call returns.
pub(crate) struct FilePickOperation {
    scope: Scope,
    _work: NativeWork,
    picker_admission: PickAdmission,
}

impl RemoteClient {
    pub(crate) fn begin_file_pick(&self, selection: &SourceSelection) -> Result<FilePickOperation, &'static str> {
        let work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let picker_admission = self.core.native_file_picker.begin()?;
        Ok(FilePickOperation { scope, _work: work, picker_admission })
    }

    /// Config is resolved from the trusted native installation, not IPC.
    /// choose is the existing Rust system-dialog callback; server or renderer
    /// supplied paths must never be accepted in lieu of that callback.
    pub(crate) fn pick_native_file(&self, operation: FilePickOperation, purpose: FilePickPurpose,
        config: NativeFileConfig, choose: impl FnOnce() -> Result<Option<PathBuf>, &'static str>)
        -> Result<Option<FileChoice>, ClientError> {
        let scope = &operation.scope;
        self.check(scope)?;
        let session = self.authenticated_session(scope, None)?;
        self.check_transfer_session(scope, &session)?;
        let choice_scope = choice_scope(scope, &session)?;
        let Some(selected) = choose()? else { return Ok(None); };
        self.check_transfer_session(scope, &session)?;
        let native = self.core.native_file_owner.acquire(&self.core.root, config)
            .map_err(|_| "client.selection_unavailable")?;
        let choice = self.core.native_file_picker.publish(&operation.picker_admission, &native,
            choice_scope, purpose, selected, || self.check_transfer_session(scope, &session))?;
        Ok(Some(choice))
    }

    /// Local presentation cleanup only. No server request, task cancellation,
    /// staging deletion or accepted-operation owner is touched.
    pub(crate) fn discard_unused_file_choices(&self, selection: &SourceSelection) -> Result<(), &'static str> {
        let scope = self.selected_scope(selection)?;
        self.check(&scope)?;
        self.core.native_file_picker.revoke_source(&scope.workspace_id);
        Ok(())
    }
}

pub(super) fn choice_scope(scope: &Scope, session: &RemoteAuthenticatedSession) -> Result<ChoiceScope, &'static str> {
    session.validate().map_err(|_| "remote.authentication_binding_invalid")?;
    let storage_owner = scope.material.identity.identity().person_id().as_str();
    let device_id = scope.material.device.license().device_id().as_str();
    if session.kind != RemoteAuthenticatedSessionKind::ServerMember || session.workspace_id != scope.workspace_id
        || session.person_id != storage_owner || session.device_id != device_id {
        return Err("remote.authentication_binding_invalid");
    }
    let mut session_digest = Sha256::new();
    session_digest.update(b"yichen.remote-client.file-choice-session.v1\0");
    session_digest.update(session.session_id.as_bytes());
    session_digest.update(session.policy_generation.to_le_bytes());
    Ok(ChoiceScope { identity_epoch: scope.epoch.clone(), source_id: scope.workspace_id.clone(),
        source_revision: scope.source_revision.clone(),
        actor: TransferActor::ServerMember { member_id: session.member_id.clone()
            .ok_or("remote.authentication_binding_invalid")?, device_id: device_id.into() },
        storage_owner: storage_owner.into(), session_digest: session_digest.finalize().into() })
}
