use yichen_contracts::{AuthenticatedTransferContext, RemoteAuthenticatedSession, TransferObjectRef,
    UnifiedTransferDescriptor};
use yichen_transfer::core::{AuthorizationGuard, AuthorizationPoint, CoreError, SourceSnapshot, TransferSource};

use crate::{RemoteClient, state::{ConnectionStatus, Scope}};

use super::client_picker::choice_scope;

/// Binding is supplied only by the validated native control response. Current
/// membership/session/identity remains checked before every local IO boundary.
pub(super) struct ReceiverGuard {
    client: RemoteClient,
    scope: Scope,
    session: RemoteAuthenticatedSession,
    descriptor: UnifiedTransferDescriptor,
    context: AuthenticatedTransferContext,
}

impl ReceiverGuard {
    pub(super) fn new(client: RemoteClient, scope: Scope, session: RemoteAuthenticatedSession,
        descriptor: UnifiedTransferDescriptor, context: AuthenticatedTransferContext) -> Result<Self, CoreError> {
        yichen_transfer::validate_descriptor_limits(&descriptor, Default::default())?;
        context.validate().map_err(|_| CoreError::InvalidContract)?;
        let current = choice_scope(&scope, &session).map_err(|_| CoreError::AuthorizationDenied)?;
        if descriptor.identity.source_id != scope.workspace_id || context.source_id != scope.workspace_id
            || context.actor != current.actor { return Err(CoreError::Conflict); }
        let guard = Self { client, scope, session, descriptor, context };
        guard.authorize(&guard.context, &guard.descriptor, AuthorizationPoint::Resume)?;
        Ok(guard)
    }
}

impl AuthorizationGuard for ReceiverGuard {
    fn authorize(&self, context: &AuthenticatedTransferContext, descriptor: &UnifiedTransferDescriptor,
        _point: AuthorizationPoint) -> Result<(), CoreError> {
        if context != &self.context || descriptor != &self.descriptor { return Err(CoreError::Conflict); }
        self.client.check_transfer_session(&self.scope, &self.session).map_err(|_| CoreError::Revoked)?;
        let inner = self.client.core.inner.lock().map_err(|_| CoreError::StorageUnavailable)?;
        RemoteClient::check_locked(&inner, &self.scope).map_err(|_| CoreError::Revoked)?;
        if inner.sources.get(&self.scope.workspace_id).is_none_or(|source| source.status != ConnectionStatus::Connected) {
            return Err(CoreError::SourceUnavailable);
        }
        Ok(())
    }
}

/// A remote declaration is never a second body source. All bytes must arrive
/// through the existing BinaryDataClient and its canonical range ticket.
pub(super) struct DescriptorSource(pub UnifiedTransferDescriptor);
impl TransferSource for DescriptorSource {
    fn describe(&self) -> Result<SourceSnapshot, CoreError> {
        Ok(SourceSnapshot { object: self.0.source.clone(), total_bytes: self.0.total_bytes })
    }
    fn read_chunk(&mut self, _: &TransferObjectRef, _: u64, _: u32) -> Result<Vec<u8>, CoreError> {
        Err(CoreError::SourceUnavailable)
    }
}
