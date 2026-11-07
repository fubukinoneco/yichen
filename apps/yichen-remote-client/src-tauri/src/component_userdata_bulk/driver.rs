//! Typed ownership/finalization around the existing upload driver. Network
//! retries, channel drain and task progress stay in NativeUploadDriver.
use std::sync::Arc;

use yichen_interconnect::client::ClientError;
use yichen_transfer::core::{CoreError, SourceSnapshot, TransferSource};

use crate::{
    component_projection::PortLease,
    native_files::{
        NativeUploadCompletion, NativeUploadDriver, NativeUploadFence,
        NativeUploadIntent, NativeUploadResult,
    },
    state::NativeWork,
};

use super::{CapturedUserDataCall, SealedOwnedBytes, UserDataStageReference, stage::OwnedByteBody};

/// The original ToolIntent holds this value and its original NativeUploadIntent.
/// Sealing consumes the mutable input once; retries reuse the same immutable
/// body, native operation and cursor facts without restaging the bytes.
pub(crate) struct HeldUserDataUpload {
    body: OwnedByteBody,
    call: Arc<CapturedUserDataCall>,
    reference: UserDataStageReference,
}

impl HeldUserDataUpload {
    pub(crate) fn from_sealed(sealed: SealedOwnedBytes<()>) -> Self {
        let (body, call, reference, ()) = sealed.into_driver_parts();
        Self {
            body,
            call: Arc::new(call),
            reference,
        }
    }

    pub(crate) fn call(&self) -> &CapturedUserDataCall {
        &self.call
    }
    pub(crate) fn reference(&self) -> &UserDataStageReference {
        &self.reference
    }

    pub(crate) fn source(&self) -> Result<SourceSnapshot, CoreError> {
        self.body.describe()
    }

    /// The original ToolIntent creates the finite userdata intent once from
    /// this sealed source and the captured component/path. Its finalizer also
    /// keeps the original mutation sequence/key, rather than preparing one
    /// again on unknown completion. No wire intent is constructed here.
    pub(crate) fn run_original<T>(
        &mut self,
        intent: &mut NativeUploadIntent,
        admitted_work: &mut Option<NativeWork>,
        explicit_resume: bool,
        finalize: impl FnOnce(
            &Arc<PortLease>,
            &CapturedUserDataCall,
            &UserDataStageReference,
            &NativeUploadCompletion,
        ) -> Result<T, ClientError>,
    ) -> NativeUploadResult<T> {
        let outcome = (|| {
            if intent.request().operation_id != self.call.binding.operation_id {
                return Err("transfer.conflict".into());
            }
            let port = if intent.originally_dispatched() {
                self.call.check_after_dispatch()?
            } else {
                self.call.check_before_dispatch()?
            };
            let (client, scope, session) = port.native_file_context();
            // Only executing work owns global admission. Idle stages and
            // paused/unknown original intents retain bytes, not these permits.
            let bulk = client.core.native_file_owner.begin_bulk()?;
            let work = admitted_work.take().ok_or("remote.control_busy")?;
            let driver = NativeUploadDriver::new(
                client.clone(),
                scope.clone(),
                session.clone(),
                work,
                bulk,
            )
            .with_origin_fence(Arc::new(UserDataUploadFence(Arc::clone(&self.call))));
            let call = Arc::clone(&self.call);
            let reference = &self.reference;
            Ok(
                driver.run(intent, &mut self.body, explicit_resume, |completion| {
                    call.check_after_dispatch()?;
                    finalize(&port, &call, reference, completion)
                }),
            )
        })();
        match outcome {
            Ok(result) => result,
            Err(error) => {
                // A denied/not-running operation may retain original intent
                // metadata and bytes, but not global execution admission.
                NativeUploadResult {
                    outcome: Err(error),
                    resources_draining: false,
                }
            }
        }
    }
}

struct UserDataUploadFence(Arc<CapturedUserDataCall>);

impl NativeUploadFence for UserDataUploadFence {
    fn check_captured_source(&self) -> Result<(), ClientError> {
        self.0.check_after_dispatch().map(|_| ())
    }

    fn check_before_enqueue(&self) -> Result<(), ClientError> {
        self.0.check_before_dispatch().map(|_| ())
    }
}
