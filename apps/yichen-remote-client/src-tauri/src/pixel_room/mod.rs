mod request;
mod response;

pub use request::{PixelRoomMutation, PixelRoomRead};

use yichen_contracts::WorkspaceRemoteCapabilityInvokeResult;
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, capability::Module};

impl RemoteClient {
    pub fn pixel_room_read(&self, selection: &SourceSelection, read: PixelRoomRead)
        -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        let wire_read = read.wire_bounded();
        self.fixed_read(&scope, Module::PixelRoom,
            |session, now| {
                // Validate the caller's original limit before narrowing it for the wire response.
                read.validate_arguments(session, now)?;
                wire_read.invocation(session, now)
            },
            |data, session| wire_read.validate_result(data, session))
    }

    pub fn pixel_room_mutate(&self, selection: &SourceSelection, mutation: PixelRoomMutation)
        -> Result<WorkspaceRemoteCapabilityInvokeResult, ClientError> {
        let _work = self.admit()?;
        let scope = self.selected_scope(selection)?;
        self.fixed_mutation(&scope, Module::PixelRoom,
            |session, now| mutation.invocation(session, now),
            |data, session| mutation.validate_result(data, session))
    }
}

#[cfg(test)]
mod tests;
