//! Finite native admission for the shell's original user-file transfers.
//! The renderer supplies opaque choices and published refs, never file paths.
use yichen_contracts::{WorkspaceTransferDownloadDestinationChoice, WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView,
    WorkspaceTransferUploadRequest};
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, native_files::{BulkPermit, NativeFileConfig},
    state::{NativeWork, Scope}};

pub(crate) struct WorkspaceFileTransferOperation {
    pub(crate) scope: Scope,
    pub(crate) work: NativeWork,
    pub(crate) bulk: Option<BulkPermit>,
    pub(crate) choice: crate::native_files::workspace_port::WorkspaceFileChoice,
}

impl RemoteClient {
    pub(crate) fn begin_workspace_upload(&self, selection: &SourceSelection,
        request: &WorkspaceTransferUploadRequest) -> Result<WorkspaceFileTransferOperation, ClientError> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        let mut operation = self.begin_workspace_file_transfer(selection, &request.workspace_id)?;
        operation.choice = crate::native_files::workspace_port::capture_upload(self, &operation.scope, request)?;
        Ok(operation)
    }

    pub(crate) fn begin_workspace_download(&self, selection: &SourceSelection,
        request: &WorkspaceTransferDownloadRequest) -> Result<WorkspaceFileTransferOperation, ClientError> {
        request.validate().map_err(|_| "transfer.invalid_request")?;
        if matches!(&request.destination_choice, Some(WorkspaceTransferDownloadDestinationChoice::OverwriteExisting)) {
            return Err("transfer.invalid_request".into());
        }
        let mut operation = self.begin_workspace_file_transfer(selection, &request.workspace_id)?;
        operation.choice = crate::native_files::workspace_port::capture_download(self, &operation.scope, request)?;
        Ok(operation)
    }

    fn begin_workspace_file_transfer(&self, selection: &SourceSelection, workspace_id: &str)
        -> Result<WorkspaceFileTransferOperation, ClientError> {
        if selection.workspace_id != workspace_id { return Err("remote.request_context_changed".into()); }
        // Refuse before spawn_blocking instead of accumulating waiting workers.
        let work = self.try_admit()?;
        let scope = self.selected_scope(selection)?;
        let bulk = self.core.native_file_owner.begin_bulk()?;
        Ok(WorkspaceFileTransferOperation { scope, work, bulk: Some(bulk),
            choice: crate::native_files::workspace_port::WorkspaceFileChoice::Unselected })
    }

    pub(crate) fn upload_workspace_file(&self, operation: WorkspaceFileTransferOperation,
        request: WorkspaceTransferUploadRequest, config: NativeFileConfig)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        crate::native_files::workspace_port::upload(self, operation, request, config)
    }

    pub(crate) fn download_workspace_file(&self, operation: WorkspaceFileTransferOperation,
        request: WorkspaceTransferDownloadRequest, config: NativeFileConfig)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        crate::native_files::workspace_port::download(self, operation, request, config)
    }
}
