//! Component-only adapter over the original shared canonical upload driver.
use std::sync::Arc;

use yichen_contracts::{LlmToolboxAssetBinding, TransferEnqueueRequest, TransferResourceRequest};
use yichen_interconnect::client::ClientError;
use yichen_transfer::core::TransferSource;

use crate::{component_projection::PortLease, native_files::{BulkPermit,
    NativeUploadCompletion, NativeUploadDriver, NativeUploadFence, NativeUploadIntent}, state::NativeWork};

pub(super) struct UploadIntent(NativeUploadIntent);
impl UploadIntent {
    pub(super) fn new(request: TransferEnqueueRequest) -> Result<Self, ClientError> {
        if !matches!(&request.resource, TransferResourceRequest::ComponentAssetUpload { .. }) {
            return Err("transfer.invalid_request".into());
        }
        Ok(Self(NativeUploadIntent::new(request)?))
    }
    pub(super) fn request(&self) -> &TransferEnqueueRequest { self.0.request() }
}

pub(crate) type ComponentUploadCompletion = NativeUploadCompletion;

struct ComponentFence(Arc<PortLease>);
impl NativeUploadFence for ComponentFence {
    fn check_captured_source(&self) -> Result<(), ClientError> { self.0.check_captured_source() }
    fn check_before_enqueue(&self) -> Result<(), ClientError> {
        if self.0.is_current() { Ok(()) } else { Err("remote.request_context_changed".into()) }
    }
}

pub(super) struct UploadDriver(NativeUploadDriver);
impl UploadDriver {
    pub(super) fn new(port: Arc<PortLease>, work: NativeWork, bulk: BulkPermit) -> Self {
        let (client, scope, session) = port.native_file_context();
        let driver = NativeUploadDriver::new(client.clone(), scope.clone(), session.clone(), work, bulk)
            .with_origin_fence(Arc::new(ComponentFence(port)));
        Self(driver)
    }
    pub(super) fn run(self, intent: &mut UploadIntent, source: &mut dyn TransferSource,
        finalize: impl FnOnce(&ComponentUploadCompletion) -> Result<LlmToolboxAssetBinding, ClientError>)
        -> Result<LlmToolboxAssetBinding, ClientError> {
        self.0.run(&mut intent.0, source, false, finalize).outcome
    }
}
