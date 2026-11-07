mod request;
mod response;

pub use request::{ConversationMutation, ConversationRead, ConversationTarget, ConversationThreadCursor};

use yichen_contracts::WorkspaceRemoteCapabilityInvokeResult;
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, capability::Module};

impl RemoteClient {
    pub fn conversation_read(&self, selection: &SourceSelection, read: ConversationRead)
        -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        self.fixed_read(&scope, Module::Conversation,
            |session, now| read.invocation(session, now),
            |data, session| read.validate_result(data, session))
    }

    pub fn conversation_mutate(&self, selection: &SourceSelection, mutation: ConversationMutation)
        -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        self.fixed_mutation(&scope, Module::Conversation,
            |session, now| mutation.invocation(session, now),
            |data, session| mutation.validate_result(data, session))
    }
}

#[cfg(test)]
mod tests;
