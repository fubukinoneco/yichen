//! Owned-fixture-only facade for the actual shell business consumer. It does
//! not substitute a source, sink, authenticated transport or task receipt.
use std::path::{Path, PathBuf};

use yichen_contracts::{TransferCommitReceipt, UnifiedTransferDescriptor, UnifiedTransferIdentity,
    WorkspaceTransferDownloadRequest, WorkspaceTransferTaskView, WorkspaceTransferUploadRequest};
use yichen_file_worker::FileWorkerConfig;
use yichen_interconnect::client::ClientError;

use crate::{RemoteClient, SourceSelection, native_files::{FileChoice, FilePickPurpose}};

pub struct OwnedWorkspaceFileChoice {
    pub reference: String,
    pub display_name: String,
    pub size_bytes: Option<u64>,
}

#[derive(Debug)]
pub struct OwnedUploadSourceSnapshot {
    pub record_id: String,
    pub identity: UnifiedTransferIdentity,
    pub descriptor: Option<UnifiedTransferDescriptor>,
    pub accepted_sequence: Option<u64>,
    pub verified_offsets: Vec<u64>,
    pub verified_bytes: u64,
    pub source_fingerprint: String,
    pub dispatched: bool,
    pub finish_dispatched: bool,
    pub receipt: Option<TransferCommitReceipt>,
}

pub struct OwnedWorkspaceFileConsumer {
    client: RemoteClient,
    root: PathBuf,
    config: FileWorkerConfig,
}

impl OwnedWorkspaceFileConsumer {
    pub fn new(client: RemoteClient, owned_root: &Path, config: FileWorkerConfig) -> Result<Self, ClientError> {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize()
            .map_err(|_| "owned_fixture.workspace_unavailable")?;
        let approved = workspace.join(".validation/component-consumer-20261009").canonicalize()
            .map_err(|_| "owned_fixture.root_unavailable")?;
        let root = owned_root.canonicalize().map_err(|_| "owned_fixture.root_unavailable")?;
        if root.parent() != Some(approved.as_path()) || !root.is_dir()
            || !root.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with("actual-")) {
            return Err("owned_fixture.root_outside_approval".into());
        }
        Ok(Self { client, root, config })
    }

    pub fn pick_upload(&self, selection: &SourceSelection, selected: &Path) -> Result<OwnedWorkspaceFileChoice, ClientError> {
        self.pick(selection, selected, FilePickPurpose::UploadSource)
    }
    pub fn pick_download(&self, selection: &SourceSelection, selected: &Path) -> Result<OwnedWorkspaceFileChoice, ClientError> {
        self.pick(selection, selected, FilePickPurpose::DownloadDestination)
    }
    fn pick(&self, selection: &SourceSelection, selected: &Path, purpose: FilePickPurpose)
        -> Result<OwnedWorkspaceFileChoice, ClientError> {
        let parent = selected.parent().ok_or("owned_fixture.selection_invalid")?.canonicalize()
            .map_err(|_| "owned_fixture.selection_invalid")?;
        if !parent.starts_with(&self.root) { return Err("owned_fixture.file_outside_root".into()); }
        let selected = parent.join(selected.file_name().ok_or("owned_fixture.selection_invalid")?);
        let operation = self.client.begin_file_pick(selection)?;
        let FileChoice { reference, display_name, size_bytes, .. } = self.client.pick_native_file(operation, purpose,
            self.config.clone(), || Ok(Some(selected)))?.ok_or("owned_fixture.selection_invalid")?;
        Ok(OwnedWorkspaceFileChoice { reference, display_name, size_bytes })
    }

    pub fn upload(&self, selection: &SourceSelection, request: WorkspaceTransferUploadRequest)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        let operation = self.client.begin_workspace_upload(selection, &request)?;
        self.client.upload_workspace_file(operation, request, self.config.clone())
    }
    pub fn stop_upload_after_verified_for_fixture(&self, operation: &str, count: usize) -> Result<(), ClientError> {
        if !self.client.core.root.starts_with(&self.root) { return Err("owned_fixture.root_outside_approval".into()); }
        self.client.core.native_file_picker.arm_workspace_upload_after_verified(operation, count)
    }
    pub fn upload_source_snapshot(&self, selection: &SourceSelection, request: &WorkspaceTransferUploadRequest)
        -> Result<OwnedUploadSourceSnapshot, ClientError> {
        if !self.client.core.root.starts_with(&self.root) { return Err("owned_fixture.root_outside_approval".into()); }
        let scope = self.client.selected_scope(selection)?;
        crate::native_files::workspace_port::upload_source_snapshot(&self.client, &scope, request, self.config.clone())
    }
    pub fn transfer_feedback_for_fixture(&self) -> Result<Vec<String>, ClientError> {
        if !self.client.core.root.starts_with(&self.root) { return Err("owned_fixture.root_outside_approval".into()); }
        let package = serde_json::to_value(self.client.core.diagnostics.package()?).map_err(|_| "client.diagnostics_unavailable")?;
        Ok(package["events"].as_array().ok_or("client.diagnostics_unavailable")?.iter()
            .filter(|event| event["stage"] == "transfer")
            .filter_map(|event| event["outcome"].as_str().map(str::to_owned)).collect())
    }
    pub fn download(&self, selection: &SourceSelection, request: WorkspaceTransferDownloadRequest)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        let operation = self.client.begin_workspace_download(selection, &request)?;
        self.client.download_workspace_file(operation, request, self.config.clone())
    }

    /// Exercise the shell's exact begin/worker boundary without a mock picker
    /// or preventing presentation cleanup while original work is pending.
    pub fn upload_after_unused_choice_discard(&self, selection: &SourceSelection, request: WorkspaceTransferUploadRequest)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        let operation = self.client.begin_workspace_upload(selection, &request)?;
        self.client.discard_unused_file_choices(selection)?;
        self.client.upload_workspace_file(operation, request, self.config.clone())
    }

    pub fn download_after_unused_choice_discard(&self, selection: &SourceSelection, request: WorkspaceTransferDownloadRequest)
        -> Result<WorkspaceTransferTaskView, ClientError> {
        let operation = self.client.begin_workspace_download(selection, &request)?;
        self.client.discard_unused_file_choices(selection)?;
        self.client.download_workspace_file(operation, request, self.config.clone())
    }
}
