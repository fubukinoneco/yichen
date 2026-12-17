//! Native, owner-scoped Task draft dispatch on the existing private-tool broker.

use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use yichen_contracts::SIDECAR_MAX_HOST_PAYLOAD_BYTES;

use crate::private_tool_measurements::{
    PrivateToolDomainOutcome, RecordedTaskDraftIo, start_task_draft_measurement,
    task_draft_host_result,
};

use super::*;

pub(crate) const NATIVE_TASK_DRAFT_OPERATION: &str = "llm.workbench.task_draft.v1";
const GRANT_REQUIRED: &str = "llm.workbench.private_tool.task_draft_grant_required";
const DEADLINE: &str = "llm.workbench.private_tool.task_draft_deadline_exceeded";
const INVALID_IMAGE: &str = "llm.workbench.private_tool.task_draft_image_invalid";
pub(crate) const NATIVE_TASK_DRAFT_IMAGE_MAX_BYTES: usize = 1_310_720;
const MAX_PENDING_IMAGE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeTaskDraftAccess {
    Read,
    Write,
}

/// The original native Attempt inputs. The argument object does not select an
/// owner, Task, draft, path, or authority. The owner closes over its own handle.
pub(crate) struct NativeTaskDraftCall<'a> {
    pub(crate) loan_id: &'a str,
    pub(crate) external_task_ref: &'a str,
    pub(crate) execution_id: &'a str,
    pub(crate) attempt_ref: &'a str,
    pub(crate) binding: &'a PrivateToolBinding,
    pub(crate) access: NativeTaskDraftAccess,
    pub(crate) deadline: Instant,
    pub(crate) arguments: &'a Value,
}

/// Only observed business facts come from a native owner. The broker issues all
/// attempt IDs, receipt/provenance and timing. A lost/ambiguous effect is Err,
/// not a successful zero-byte result.
pub(crate) struct NativeTaskDraftResult {
    result: Value,
    written_bytes: u64,
    committed: bool,
    disposition: &'static str,
    inline_image: Option<NativeTaskDraftImage>,
}

impl NativeTaskDraftResult {
    pub(crate) fn new(result: Value, written_bytes: u64) -> Self {
        Self {
            result,
            written_bytes,
            committed: written_bytes != 0,
            disposition: "applied",
            inline_image: None,
        }
    }

    /// For an observed publication even if its payload is empty.
    pub(crate) fn committed(result: Value, written_bytes: u64) -> Self {
        Self {
            committed: true,
            ..Self::new(result, written_bytes)
        }
    }

    pub(crate) fn validation_failed(result: Value) -> Self {
        Self {
            disposition: "validation_failed",
            ..Self::new(result, 0)
        }
    }

    pub(crate) fn with_inline_image(mut self, image: NativeTaskDraftImage) -> Self {
        self.inline_image = Some(image);
        self
    }
}

/// The native owner opens its approved immutable input. The Workbench never
/// resolves a path or fetches a URL from a model argument or tool result.
pub(crate) struct NativeTaskDraftImage {
    fingerprint: TaskDraftImageFingerprint,
    bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct TaskDraftImageContent {
    media_type: String,
    sha256: String,
}

pub(super) struct TaskDraftImageFingerprint {
    attachment_ref: String,
    content: TaskDraftImageContent,
}

impl TaskDraftImageFingerprint {
    fn wire(&self, data_base64: String) -> Value {
        json!({"attachment_ref": self.attachment_ref, "media_type": self.content.media_type,
            "sha256": self.content.sha256, "data_base64": data_base64})
    }
}

impl NativeTaskDraftImage {
    pub(crate) fn new(
        attachment_ref: &str,
        media_type: &str,
        sha256: &str,
        bytes: Vec<u8>,
    ) -> Result<Self, &'static str> {
        let media_matches = match media_type {
            "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            "image/jpeg" => bytes.starts_with(b"\xff\xd8\xff"),
            "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
            "image/webp" => {
                bytes.starts_with(b"RIFF") && bytes.get(8..12).is_some_and(|tag| tag == b"WEBP")
            }
            _ => false,
        };
        if !valid_ref(attachment_ref)
            || !valid_digest(sha256)
            || !media_matches
            || bytes.len() > NATIVE_TASK_DRAFT_IMAGE_MAX_BYTES
            || format!("{:x}", Sha256::digest(&bytes)) != sha256
        {
            return Err(INVALID_IMAGE);
        }
        Ok(Self {
            fingerprint: TaskDraftImageFingerprint {
                attachment_ref: attachment_ref.to_owned(),
                content: TaskDraftImageContent {
                    media_type: media_type.to_owned(),
                    sha256: sha256.to_owned(),
                },
            },
            bytes,
        })
    }
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct TaskDraftVisionInputReceipt {
    attachment_ref: String,
    sha256: String,
    media_type: String,
    tool_attempt_ref: String,
    execution_id: String,
    provider_attempt_ref: String,
    transport_call_id: String,
}

impl TaskDraftVisionInputReceipt {
    fn dispatch_key(&self) -> (String, String, String) {
        (
            self.execution_id.clone(),
            self.provider_attempt_ref.clone(),
            self.transport_call_id.clone(),
        )
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct TaskDraftDeliveredImage {
    pub(crate) attachment_ref: String,
    pub(crate) sha256: String,
}

struct PendingImagePixels {
    bytes: Vec<u8>,
    attempts: usize,
}

/// A loan keeps fingerprints and original receipts, not the book's pixels.
/// Each unreceipted attempt holds a share of one immutable content buffer.
pub(super) struct TaskDraftImages {
    pending_limit: usize,
    pending_bytes: usize,
    pending: HashMap<TaskDraftImageContent, PendingImagePixels>,
    fingerprints: HashMap<String, TaskDraftImageContent>,
    receipts: BTreeMap<AttemptKey, TaskDraftVisionInputReceipt>,
    receipted_dispatches: HashSet<(String, String, String)>,
}

impl Default for TaskDraftImages {
    fn default() -> Self {
        Self {
            pending_limit: MAX_PENDING_IMAGE_BYTES,
            pending_bytes: 0,
            pending: HashMap::new(),
            fingerprints: HashMap::new(),
            receipts: BTreeMap::new(),
            receipted_dispatches: HashSet::new(),
        }
    }
}

impl TaskDraftImages {
    fn can_retain(&self, image: &NativeTaskDraftImage) -> bool {
        let fingerprint = &image.fingerprint;
        if self
            .fingerprints
            .get(&fingerprint.attachment_ref)
            .is_some_and(|original| original != &fingerprint.content)
        {
            return false;
        }
        match self.pending.get(&fingerprint.content) {
            Some(pixels) => pixels.attempts < usize::MAX && pixels.bytes.len() == image.bytes.len(),
            None => self
                .pending_bytes
                .checked_add(image.bytes.len())
                .is_some_and(|total| total <= self.pending_limit),
        }
    }

    fn retain(&mut self, image: NativeTaskDraftImage) -> TaskDraftImageFingerprint {
        let NativeTaskDraftImage { fingerprint, bytes } = image;
        self.fingerprints
            .entry(fingerprint.attachment_ref.clone())
            .or_insert_with(|| fingerprint.content.clone());
        let pixels = self
            .pending
            .entry(fingerprint.content.clone())
            .or_insert_with(|| {
                self.pending_bytes += bytes.len();
                PendingImagePixels { bytes, attempts: 0 }
            });
        pixels.attempts += 1;
        fingerprint
    }

    fn acknowledge(
        &mut self,
        key: AttemptKey,
        receipt: TaskDraftVisionInputReceipt,
        image: &TaskDraftImageFingerprint,
    ) {
        let std::collections::btree_map::Entry::Vacant(entry) = self.receipts.entry(key) else {
            return;
        };
        self.receipted_dispatches.insert(receipt.dispatch_key());
        entry.insert(receipt);
        if let Some(pixels) = self.pending.get_mut(&image.content) {
            pixels.attempts -= 1;
            if pixels.attempts == 0 {
                self.pending_bytes -= pixels.bytes.len();
                self.pending.remove(&image.content);
            }
        }
    }

    pub(super) fn clear_pending(&mut self) {
        self.pending.clear();
        self.pending_bytes = 0;
    }

    pub(super) fn completed_payload(
        &self,
        key: &AttemptKey,
        result: &Value,
        image: Option<&TaskDraftImageFingerprint>,
    ) -> Result<Value, &'static str> {
        let Some(image) = image else {
            return Ok(completed_payload(result, Vec::new()));
        };
        if self.receipts.contains_key(key) {
            let mut payload = completed_payload(result, Vec::new());
            payload["image_delivery_state"] = json!("receipted");
            return Ok(payload);
        }
        let pixels = self.pending.get(&image.content).ok_or(UNKNOWN)?;
        Ok(completed_payload(
            result,
            vec![image.wire(STANDARD.encode(&pixels.bytes))],
        ))
    }

    #[cfg(test)]
    pub(super) fn set_pending_limit_for_test(&mut self, bytes: usize) {
        assert!(self.pending.is_empty());
        self.pending_limit = bytes;
    }

    #[cfg(test)]
    pub(super) fn pending_bytes_for_test(&self) -> usize {
        self.pending_bytes
    }
}

type NativeTaskDraftCallback = dyn for<'a> Fn(NativeTaskDraftCall<'a>) -> Result<NativeTaskDraftResult, &'static str>
    + Send
    + Sync;

/// Native composition only; never serde or a renderer callback registry. The
/// registered callback must be limited to bounded local draft operations, and
/// must not reenter Workbench, use network/provider tools or grant file access.
pub(crate) struct NativeTaskDraftGrant {
    external_task_ref: String,
    bindings: HashMap<PrivateToolBinding, NativeTaskDraftAccess>,
    image_delivery: HashSet<PrivateToolBinding>,
    callback: Box<NativeTaskDraftCallback>,
}

impl NativeTaskDraftGrant {
    pub(crate) fn new(
        external_task_ref: &str,
        bindings: Vec<(PrivateToolBinding, NativeTaskDraftAccess)>,
        callback: impl for<'a> Fn(
            NativeTaskDraftCall<'a>,
        ) -> Result<NativeTaskDraftResult, &'static str>
        + Send
        + Sync
        + 'static,
    ) -> Result<Self, &'static str> {
        if !valid_scope(external_task_ref) || bindings.is_empty() {
            return Err(INVALID);
        }
        let mut exact = HashMap::with_capacity(bindings.len());
        for (binding, access) in bindings {
            if binding.host_operation != NATIVE_TASK_DRAFT_OPERATION
                || !binding.validate()
                || exact.insert(binding, access).is_some()
            {
                return Err(INVALID);
            }
        }
        Ok(Self {
            external_task_ref: external_task_ref.to_owned(),
            bindings: exact,
            image_delivery: HashSet::new(),
            callback: Box::new(callback),
        })
    }

    pub(crate) fn with_image_delivery(
        mut self,
        bindings: Vec<PrivateToolBinding>,
    ) -> Result<Self, &'static str> {
        for binding in bindings {
            if self.bindings.get(&binding) != Some(&NativeTaskDraftAccess::Read)
                || !self.image_delivery.insert(binding)
            {
                return Err(SCOPE_MISMATCH);
            }
        }
        Ok(self)
    }
}

impl PrivateToolHost {
    pub(crate) fn bind_task_draft(
        &self,
        handle: &PrivateToolLoan,
        grant: Option<NativeTaskDraftGrant>,
    ) -> Result<(), &'static str> {
        let mut state = self.lock()?;
        let loan = lookup_loan_mut(&mut state, handle)?;
        if loan.phase != PrivateToolLoanPhase::Borrowed || loan.task_draft.is_some() {
            return Err(LIFECYCLE);
        }
        let Some(exact) = grant.as_ref() else {
            return require_captured(loan);
        };
        if !matches!(
            loan.caller.caller_kind,
            PrivateToolCallerKind::Module
                | PrivateToolCallerKind::Component
                | PrivateToolCallerKind::Beichen
        ) || (loan.caller.caller_kind == PrivateToolCallerKind::Beichen
            && (exact.bindings.len() != loan.declaration.bindings.len()
                || !exact.image_delivery.is_empty()))
        {
            return Err(SCOPE_MISMATCH);
        }
        loan.session
            .as_ref()
            .ok_or(SCOPE_MISMATCH)?
            .require_current()?;
        if draft_bindings(loan).count() != exact.bindings.len()
            || !draft_bindings(loan).all(|binding| exact.bindings.contains_key(binding))
        {
            return Err(SCOPE_MISMATCH);
        }
        loan.task_draft = grant.map(Arc::new);
        Ok(())
    }

    pub(crate) fn require_task_draft_external_ref(
        &self,
        handle: &PrivateToolLoan,
        external_task_ref: Option<&str>,
    ) -> Result<(), &'static str> {
        let mut state = self.lock()?;
        require_external_task_ref(lookup_loan_mut(&mut state, handle)?, external_task_ref)
    }

    pub(crate) fn task_draft_image_delivery_bindings(
        &self,
        handle: &PrivateToolLoan,
    ) -> Result<Vec<PrivateToolBinding>, &'static str> {
        let mut state = self.lock()?;
        let loan = lookup_loan_mut(&mut state, handle)?;
        require_current_session(loan)?;
        let Some(grant) = &loan.task_draft else {
            return Ok(Vec::new());
        };
        Ok(loan
            .declaration
            .bindings
            .iter()
            .filter(|binding| grant.image_delivery.contains(*binding))
            .cloned()
            .collect())
    }

    /// Trusted Workbench callback emitted only from the positive provider wire
    /// receipt, never from tool-result production or from model/renderer JSON.
    pub(crate) fn record_task_draft_vision_inputs(
        &self,
        handle: &PrivateToolLoan,
        root: &NativeRootBinding,
        execution_id: &str,
        receipts: Vec<TaskDraftVisionInputReceipt>,
    ) -> Result<(), &'static str> {
        if receipts.is_empty() || receipts.len() > 16 || !valid_ref(execution_id) {
            return Err(INVALID_IMAGE);
        }
        let mut state = self.lock()?;
        let loan = lookup_loan_mut(&mut state, handle)?;
        require_current_session(loan)?;
        require_root(loan, root)?;
        if !accepts_original_receipt(loan) || loan.task_draft.is_none() {
            return Err(LIFECYCLE);
        }
        let mut validated = BTreeMap::new();
        let mut new_dispatches = HashSet::new();
        for receipt in receipts {
            if receipt.execution_id != execution_id
                || !valid_ref(&receipt.tool_attempt_ref)
                || !valid_ref(&receipt.provider_attempt_ref)
                || !valid_ref(&receipt.transport_call_id)
            {
                return Err(SCOPE_MISMATCH);
            }
            let key = (
                receipt.execution_id.clone(),
                receipt.tool_attempt_ref.clone(),
            );
            let image = loan
                .attempts
                .get(&key)
                .and_then(|attempt| attempt.inline_image.as_ref())
                .ok_or(SCOPE_MISMATCH)?;
            if image.attachment_ref != receipt.attachment_ref
                || image.content.sha256 != receipt.sha256
                || image.content.media_type != receipt.media_type
                || validated
                    .get(&key)
                    .is_some_and(|earlier| earlier != &receipt)
            {
                return Err(SCOPE_MISMATCH);
            }
            match loan.task_draft_images.receipts.get(&key) {
                Some(original) if original != &receipt => return Err(SCOPE_MISMATCH),
                None if !loan.task_draft_images.pending.contains_key(&image.content) => {
                    return Err(UNKNOWN);
                }
                None if !validated.contains_key(&key) => {
                    let dispatch_key = receipt.dispatch_key();
                    if loan
                        .task_draft_images
                        .receipted_dispatches
                        .contains(&dispatch_key)
                        || !new_dispatches.insert(dispatch_key)
                    {
                        return Err(SCOPE_MISMATCH);
                    }
                }
                _ => {}
            }
            validated.insert(key, receipt);
        }
        for (key, receipt) in validated {
            let image = loan
                .attempts
                .get(&key)
                .and_then(|attempt| attempt.inline_image.as_ref())
                .ok_or(SCOPE_MISMATCH)?;
            loan.task_draft_images.acknowledge(key, receipt, image);
        }
        Ok(())
    }

    pub(crate) fn delivered_task_draft_images(
        &self,
        handle: &PrivateToolLoan,
    ) -> Result<Vec<TaskDraftDeliveredImage>, &'static str> {
        let mut state = self.lock()?;
        let loan = lookup_loan_mut(&mut state, handle)?;
        require_current_session(loan)?;
        let delivered: BTreeMap<_, _> = loan
            .task_draft_images
            .receipts
            .values()
            .map(|receipt| (receipt.attachment_ref.as_str(), receipt.sha256.as_str()))
            .collect();
        Ok(delivered
            .into_iter()
            .map(|(attachment_ref, sha256)| TaskDraftDeliveredImage {
                attachment_ref: attachment_ref.to_owned(),
                sha256: sha256.to_owned(),
            })
            .collect())
    }
}

fn completed_payload(result: &Value, attachments: Vec<Value>) -> Value {
    json!({"state": "completed", "response": result, "attachments": attachments})
}

fn fits_image_result(result: &Value, image: &NativeTaskDraftImage) -> bool {
    // The base64 alphabet needs no JSON escaping. Size the exact wire without
    // allocating and encoding another copy of the raw pixels before retention.
    let header = completed_payload(result, vec![image.fingerprint.wire(String::new())]);
    serde_json::to_vec(&header).is_ok_and(|wire| {
        wire.len().saturating_add(image.bytes.len().div_ceil(3) * 4)
            <= SIDECAR_MAX_HOST_PAYLOAD_BYTES
    })
}

fn draft_bindings(loan: &LoanState) -> impl Iterator<Item = &PrivateToolBinding> {
    loan.declaration
        .bindings
        .iter()
        .filter(|binding| binding.host_operation == NATIVE_TASK_DRAFT_OPERATION)
}

pub(super) fn require_captured(loan: &LoanState) -> Result<(), &'static str> {
    if loan.task_draft.is_none() && draft_bindings(loan).next().is_some() {
        return Err(GRANT_REQUIRED);
    }
    Ok(())
}

pub(super) fn require_external_task_ref(
    loan: &LoanState,
    external_task_ref: Option<&str>,
) -> Result<(), &'static str> {
    require_captured(loan)?;
    if loan
        .task_draft
        .as_ref()
        .is_some_and(|grant| Some(grant.external_task_ref.as_str()) != external_task_ref)
    {
        return Err(SCOPE_MISMATCH);
    }
    Ok(())
}

pub(super) fn prepare_admission(
    loan: &LoanState,
    call: &PrivateToolCall,
) -> Result<Option<Arc<NativeTaskDraftGrant>>, &'static str> {
    if call.request.host_operation != NATIVE_TASK_DRAFT_OPERATION {
        return Ok(None);
    }
    require_external_task_ref(loan, call.root.external_task_ref.as_deref())?;
    if call.request.current_owner_epoch.is_none() || call.request.effect_receipt_ref.is_some() {
        return Err(SCOPE_MISMATCH);
    }
    loan.task_draft.clone().ok_or(GRANT_REQUIRED).map(Some)
}

pub(super) fn dispatch(
    host: &PrivateToolHost,
    handle: &PrivateToolLoan,
    call: &PrivateToolCall,
    key: &AttemptKey,
    grant: Arc<NativeTaskDraftGrant>,
    deadline: Instant,
) -> Result<(), &'static str> {
    let (binding, access) = grant
        .bindings
        .iter()
        .find(|(binding, _)| binding.matches(&call.request))
        .ok_or(SCOPE_MISMATCH)?;
    let _lease = {
        let mut state = host.lock()?;
        let loan = lookup_loan_mut(&mut state, handle)?;
        require_current_session(loan)?;
        require_root(loan, &call.root)?;
        let pending = loan.attempts.get(key).ok_or(SCOPE_MISMATCH)?;
        if loan.phase != PrivateToolLoanPhase::Active
            || pending.phase != PrivateToolAttemptPhase::Pending
            || !pending.dispatching
            || !pending.native_task_draft
            || pending.call.authority_token != call.authority_token
            || loan
                .cancelled_executions
                .contains(&call.request.execution_id)
            || !loan
                .task_draft
                .as_ref()
                .is_some_and(|captured| Arc::ptr_eq(captured, &grant))
        {
            return Err(LIFECYCLE);
        }
        if Instant::now() >= deadline {
            return Err(DEADLINE);
        }
        loan.active_resource_leases = loan
            .active_resource_leases
            .checked_add(1)
            .ok_or(UNAVAILABLE)?;
        PrivateToolResourceLease {
            host: Arc::clone(&host.inner),
            loan_id: handle.loan_id.clone(),
            lease_token: Arc::clone(&handle.lease_token),
        }
    };
    let start = start_task_draft_measurement()?;
    let result = catch_unwind(AssertUnwindSafe(|| {
        (grant.callback)(NativeTaskDraftCall {
            loan_id: &call.loan_id,
            external_task_ref: &grant.external_task_ref,
            execution_id: &call.request.execution_id,
            attempt_ref: &call.request.attempt_ref,
            binding,
            access: *access,
            deadline,
            arguments: &call.request.arguments,
        })
    }))
    .ok()
    .and_then(Result::ok);

    let published = result.and_then(|mut result| {
        if (*access == NativeTaskDraftAccess::Read && result.committed)
            || result.result.get("inline_attachment_refs").is_some()
        {
            return None;
        }
        let mut input_media_bytes = 0;
        if let Some(image) = &result.inline_image {
            if !grant.image_delivery.contains(binding) || result.disposition != "applied" {
                return None;
            }
            result.result.as_object_mut()?.insert(
                "inline_attachment_refs".to_owned(),
                json!([image.fingerprint.attachment_ref]),
            );
            input_media_bytes = image.bytes.len() as u64;
        }
        if serde_json::to_vec(&result.result).ok()?.len() as u64 > binding.max_result_bytes {
            return None;
        }
        let io = RecordedTaskDraftIo {
            written_bytes: result.written_bytes,
            committed: result.committed,
            input_media_bytes,
        };
        Some((
            PrivateToolDomainOutcome {
                status: "succeeded".to_owned(),
                disposition: result.disposition.to_owned(),
                retryable: false,
                retry_after_unix_ms: None,
                result: result.result,
                error: None,
            },
            io,
            result.inline_image,
        ))
    });
    let unknown = || {
        task_draft_host_result(
            call,
            binding,
            start,
            PrivateToolDomainOutcome {
                status: "outcome_unknown".to_owned(),
                disposition: "outcome_unknown".to_owned(),
                retryable: false,
                retry_after_unix_ms: None,
                result: Value::Null,
                error: None,
            },
            None,
        )
    };
    let (result, inline_image) = match published {
        Some((domain, io, image)) => {
            match task_draft_host_result(call, binding, start, domain, Some(io)) {
                Ok(result)
                    if image
                        .as_ref()
                        .is_none_or(|image| fits_image_result(&result, image)) =>
                {
                    (result, image)
                }
                _ => (unknown()?, None),
            }
        }
        None => (unknown()?, None),
    };

    // A previously admitted write can finish after cancellation/retirement has
    // sealed new operations. Persist only its original evidence, never rerun it.
    let mut state = host.lock()?;
    let loan = lookup_loan_mut(&mut state, handle)?;
    if !accepts_original_receipt(loan)
        && !(loan.phase == PrivateToolLoanPhase::ReleaseFailed
            && loan.resource_retirement_pending
            && loan.release_reason == Some(ReleaseReason::NativeSessionEnded))
    {
        return Err(RELEASED);
    }
    let (result, inline_image) = match inline_image {
        Some(image) if !loan.task_draft_images.can_retain(&image) => (unknown()?, None),
        image => (result, image),
    };
    let pending = loan.attempts.get_mut(key).ok_or(SCOPE_MISMATCH)?;
    host.record_pending_result(
        pending,
        PrivateToolResultSubmission {
            loan_id: call.loan_id.clone(),
            request_id: call.request_id.clone(),
            authority_token: call.authority_token.clone(),
            execution_id: call.request.execution_id.clone(),
            generation: call.request.generation,
            attempt_ref: call.request.attempt_ref.clone(),
            controller_request_sha256: call.request.controller_request_sha256.clone(),
            request_sha256: call.request.request_sha256.clone(),
            result,
        },
    )?;
    if let Some(image) = inline_image {
        pending.inline_image = Some(loan.task_draft_images.retain(image));
    }
    Ok(())
}
