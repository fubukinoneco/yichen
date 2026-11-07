use super::*;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

pub struct RequestAdmissionCommitProof { fired: AtomicBool }
impl RequestAdmissionCommitProof {
    pub fn fired(&self) -> bool { self.fired.load(Ordering::SeqCst) }
}
pub(super) struct RequestAdmissionAckFault {
    actor: String,
    operation: String,
    proof: Arc<RequestAdmissionCommitProof>,
}
impl PostgresLocalFileStore {
    pub fn proof_request_admission_lost_ack_once(&self, actor: &str, operation: &str)
        -> Result<Arc<RequestAdmissionCommitProof>, FileError> {
        if actor.len() != 64 || !actor.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            || operation.is_empty() || operation.len() > 128
            || !operation.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-:".contains(&b)) {
            return Err(FileError::InvalidRequest);
        }
        let mut fault = self.request_admission_ack_fault.lock().map_err(|_| FileError::Unavailable)?;
        if fault.is_some() { return Err(FileError::Conflict); }
        let proof = Arc::new(RequestAdmissionCommitProof { fired: AtomicBool::new(false) });
        *fault = Some(RequestAdmissionAckFault { actor: actor.into(), operation: operation.into(), proof: proof.clone() });
        Ok(proof)
    }
    pub(super) fn request_admission_after_commit_proof(&self, rejected: &StoredIntent) -> Result<(), FileError> {
        let mut fault = self.request_admission_ack_fault.lock().map_err(|_| FileError::IntakeUncertain)?;
        if fault.as_ref().is_some_and(|fault| fault.actor == rejected.actor_binding && fault.operation == rejected.operation_id) {
            let fault = fault.take().ok_or(FileError::IntakeUncertain)?;
            fault.proof.fired.store(true, Ordering::SeqCst);
            return Err(FileError::IntakeUncertain);
        }
        Ok(())
    }
}
