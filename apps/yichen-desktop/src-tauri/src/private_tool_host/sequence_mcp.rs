//! Exact original-Task effect admission. No IPC DTO, resolver, MCP transport,
//! renderer approval, Task creation or alternate execution authority lives here.

use super::*;

const OPERATION: &str = "sequence.mcp.execute";
const ADAPTER_REQUIRED: &str = "llm.workbench.private_tool.sequence_mcp_adapter_required";
const DEADLINE: &str = "llm.workbench.private_tool.sequence_mcp_deadline_exceeded";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct FrozenSequenceMcpBinding {
    caller: NativeCallerScope,
    declaration_sha256: String,
    tool: PrivateToolBinding,
    resource_sha256: String,
}

pub(super) struct SequenceMcpAdmission {
    pub(super) binding: FrozenSequenceMcpBinding,
    pub(super) expires: Instant,
    connected: bool,
    call_tool_claimed: bool,
}

/// Issued only at the original broker's new Execute insertion. Deliberately
/// neither Clone, Serialize nor Deserialize; resource-access proofs and call
/// JSON cannot be converted into this authority.
pub(crate) struct NativeSequenceMcpAttempt {
    host: PrivateToolHost,
    loan: PrivateToolLoan,
    call: PrivateToolCall,
    binding: FrozenSequenceMcpBinding,
    _lease: PrivateToolResourceLease,
}

impl PrivateToolHost {
    /// Freeze a native owner's additional restriction before root adoption.
    ///
    /// The trusted owner must obtain `installed_original_binding` from the
    /// original installed declaration and `accepted_sequence_resource_sha256`
    /// from an independently accepted installed Sequence host/ref. That opaque
    /// canonical digest must cover the original Beichen package/head/revision/
    /// candidate/manifest and canonical node+binding+tool. This is not a resolver
    /// or evidence that arbitrary supplied business data was installed.
    /// There is deliberately no package-digest/request-digest fallback.
    pub(crate) fn bind_installed_native_sequence_mcp(
        &self,
        loan: &PrivateToolLoan,
        caller: &NativeCallerScope,
        installed_original_binding: &PrivateToolBinding,
        accepted_sequence_resource_sha256: &str,
    ) -> Result<(), &'static str> {
        if installed_original_binding.host_operation != OPERATION
            || !installed_original_binding.validate()
            || !valid_digest(accepted_sequence_resource_sha256)
        {
            return Err(INVALID);
        }
        let mut state = self.lock()?;
        let borrowed = lookup_loan_mut(&mut state, loan)?;
        if &borrowed.caller != caller
            || !matches!(
                &borrowed.caller.caller_kind,
                PrivateToolCallerKind::Component | PrivateToolCallerKind::Module
            )
            || !borrowed.declaration.bindings.contains(installed_original_binding)
        {
            return Err(SCOPE_MISMATCH);
        }
        require_sequence_session(borrowed)?;
        if !matches!(
            borrowed.phase,
            PrivateToolLoanPhase::Borrowed | PrivateToolLoanPhase::AdmissionPending
        ) || borrowed.root.is_some()
            || !borrowed.attempts.is_empty()
            || borrowed.release_reason.is_some()
        {
            return Err(LIFECYCLE);
        }
        let binding = FrozenSequenceMcpBinding {
            caller: borrowed.caller.clone(),
            declaration_sha256: borrowed.declaration.declaration_sha256.clone(),
            tool: installed_original_binding.clone(),
            resource_sha256: accepted_sequence_resource_sha256.to_owned(),
        };
        match borrowed.sequence_mcp_binding.as_ref() {
            Some(existing) if existing == &binding => Ok(()),
            Some(_) => Err(CONFLICT),
            None => {
                borrowed.sequence_mcp_binding = Some(binding);
                Ok(())
            }
        }
    }
}

/// Called only at the new Execute insertion in invoke_with_dispatch. Increment
/// the existing per-loan retirement hold before exposing the typed callback.
pub(super) fn prepare_admission(
    borrowed: &mut LoanState,
    call: &PrivateToolCall,
    expires: Instant,
    adapter_enabled: bool,
) -> Result<Option<SequenceMcpAdmission>, &'static str> {
    let binding = match borrowed.sequence_mcp_binding.as_ref() {
        Some(binding) if binding.tool.matches(&call.request) => binding.clone(),
        _ => return Ok(None),
    };
    if !adapter_enabled {
        return Err(ADAPTER_REQUIRED);
    }
    if call.request.operation != PrivateToolOperation::Execute
        || call.request.current_owner_epoch.is_none()
        || call.request.effect_receipt_ref.is_some()
        || call.caller != binding.caller
        || call.declaration.declaration_sha256 != binding.declaration_sha256
        || !call.declaration.bindings.contains(&binding.tool)
    {
        return Err(SCOPE_MISMATCH);
    }
    require_sequence_session(borrowed)?;
    if Instant::now() >= expires {
        return Err(DEADLINE);
    }
    borrowed.active_resource_leases = borrowed
        .active_resource_leases
        .checked_add(1)
        .ok_or(UNAVAILABLE)?;
    Ok(Some(SequenceMcpAdmission {
        binding,
        expires,
        connected: false,
        call_tool_claimed: false,
    }))
}

impl NativeSequenceMcpAttempt {
    pub(super) fn from_admission(
        host: PrivateToolHost,
        loan: PrivateToolLoan,
        call: PrivateToolCall,
        binding: FrozenSequenceMcpBinding,
    ) -> Self {
        let lease = PrivateToolResourceLease {
            host: Arc::clone(&host.inner),
            loan_id: loan.loan_id.clone(),
            lease_token: Arc::clone(&loan.lease_token),
        };
        Self { host, loan, call, binding, _lease: lease }
    }

    /// Observation only, never a liveness or replay permission. The adapter
    /// must use these original inputs, not replacement renderer arguments.
    pub(crate) fn request(&self) -> &GenericTransportRequest {
        &self.call.request
    }

    pub(crate) fn resource_sha256(&self) -> &str {
        &self.binding.resource_sha256
    }

    pub(crate) fn caller(&self) -> &NativeCallerScope {
        &self.call.caller
    }

    pub(crate) fn dispatch_token(&self) -> &str {
        &self.call.authority_token
    }

    pub(crate) fn dispatch_id(&self) -> &str {
        &self.call.request_id
    }

    /// Bounded local validation immediately before MCP connection IO. The
    /// caller and digest must come from the current native owner/installed ref.
    /// No broker lock escapes this method.
    pub(crate) fn checkpoint_before_connect(
        &self,
        caller: &NativeCallerScope,
        installed_resource_sha256: &str,
    ) -> Result<(), &'static str> {
        let mut state = self.host.lock()?;
        let borrowed = lookup_loan_mut(&mut state, &self.loan)?;
        {
            let (pending, issued) = original_pending(borrowed, self)?;
            require_live(borrowed, pending, issued, caller, installed_resource_sha256)?;
            if issued.connected || issued.call_tool_claimed {
                return Err(CONFLICT);
            }
        }
        self.admission_mut(borrowed)?.connected = true;
        Ok(())
    }

    /// Atomic, irreversible admission of the first CallTool only. Claim before
    /// IO; an error/unknown ACK must not clear this bit or authorize a retry.
    /// Returns the original typed request rather than accepting new inputs.
    pub(crate) fn claim_first_call_tool(
        &self,
        caller: &NativeCallerScope,
        installed_resource_sha256: &str,
    ) -> Result<&GenericTransportRequest, &'static str> {
        let mut state = self.host.lock()?;
        let borrowed = lookup_loan_mut(&mut state, &self.loan)?;
        {
            let (pending, issued) = original_pending(borrowed, self)?;
            require_live(borrowed, pending, issued, caller, installed_resource_sha256)?;
            if !issued.connected || issued.call_tool_claimed {
                return Err(CONFLICT);
            }
        }
        self.admission_mut(borrowed)?.call_tool_claimed = true;
        Ok(&self.call.request)
    }

    fn admission_mut<'a>(&self, loan: &'a mut LoanState) -> Result<&'a mut SequenceMcpAdmission, &'static str> {
        loan.attempts.get_mut(&(self.call.request.execution_id.clone(), self.call.request.attempt_ref.clone()))
            .and_then(|pending| pending.sequence_mcp.as_mut()).ok_or(SCOPE_MISMATCH)
    }

    /// Genuine original native settlement, not fabricated window authority.
    /// Once the first effect was admitted, cancellation/session loss/deadline
    /// must stop new effects without losing its eventual terminal evidence.
    /// An unclaimed attempt may settle only while its original admission lives.
    pub(crate) fn submit_result(
        &self,
        result: Value,
    ) -> Result<PrivateToolResultReceipt, &'static str> {
        let mut state = self.host.lock()?;
        let borrowed = lookup_loan_mut(&mut state, &self.loan)?;
        let admitted = {
            let (pending, issued) = original_pending(borrowed, self)?;
            if !issued.call_tool_claimed {
                require_live(
                    borrowed,
                    pending,
                    issued,
                    &self.call.caller,
                    &self.binding.resource_sha256,
                )?;
            }
            issued.call_tool_claimed
        };
        if !accepts_original_receipt(borrowed)
            && !(admitted
                && borrowed.phase == PrivateToolLoanPhase::ReleaseFailed
                && borrowed.resource_retirement_pending
                && borrowed.release_reason == Some(ReleaseReason::NativeSessionEnded))
        {
            return Err(RELEASED);
        }
        let request = &self.call.request;
        let pending = borrowed
            .attempts
            .get_mut(&(request.execution_id.clone(), request.attempt_ref.clone()))
            .ok_or(SCOPE_MISMATCH)?;
        self.host.record_pending_result(pending, PrivateToolResultSubmission {
            loan_id: self.call.loan_id.clone(),
            request_id: self.call.request_id.clone(),
            authority_token: self.call.authority_token.clone(),
            execution_id: request.execution_id.clone(),
            generation: request.generation,
            attempt_ref: request.attempt_ref.clone(),
            controller_request_sha256: request.controller_request_sha256.clone(),
            request_sha256: request.request_sha256.clone(),
            result,
        })
    }
}

fn original_pending<'a>(
    borrowed: &'a LoanState,
    attempt: &NativeSequenceMcpAttempt,
) -> Result<(&'a PendingCall, &'a SequenceMcpAdmission), &'static str> {
    if borrowed.handle.lease_token != attempt.loan.lease_token
        || borrowed.handle.loan_id != attempt.call.loan_id
        || borrowed.caller != attempt.call.caller
        || borrowed.root.as_ref() != Some(&attempt.call.root)
        || borrowed.declaration != attempt.call.declaration
        || borrowed.sequence_mcp_binding.as_ref() != Some(&attempt.binding)
    {
        return Err(SCOPE_MISMATCH);
    }
    let request = &attempt.call.request;
    let pending = borrowed
        .attempts
        .get(&(request.execution_id.clone(), request.attempt_ref.clone()))
        .ok_or(SCOPE_MISMATCH)?;
    let issued = pending.sequence_mcp.as_ref().ok_or(SCOPE_MISMATCH)?;
    // Python's original typed transport validates the canonical digest. Retain
    // that digest AND compare the whole original request, including inputs,
    // epoch, generation, step, idempotency, hashes and timeout. Do not invent a
    // second JSON canonicalization or infer current work from an accessor.
    if pending.identity != request.identity()
        || pending.call.loan_id != attempt.call.loan_id
        || pending.call.request_id != attempt.call.request_id
        || pending.call.authority_token != attempt.call.authority_token
        || pending.call.caller != attempt.call.caller
        || pending.call.root != attempt.call.root
        || pending.call.declaration != attempt.call.declaration
        || pending.call.request != *request
        || issued.binding != attempt.binding
        || pending.max_result_bytes != attempt.binding.tool.max_result_bytes
        || attempt.binding.tool.host_operation != OPERATION
        || !attempt.binding.tool.matches(request)
        || request.operation != PrivateToolOperation::Execute
        || request.current_owner_epoch.is_none()
        || request.effect_receipt_ref.is_some()
    {
        return Err(SCOPE_MISMATCH);
    }
    Ok((pending, issued))
}

fn require_live(
    borrowed: &LoanState,
    pending: &PendingCall,
    issued: &SequenceMcpAdmission,
    caller: &NativeCallerScope,
    installed_resource_sha256: &str,
) -> Result<(), &'static str> {
    if &borrowed.caller != caller
        || !valid_digest(installed_resource_sha256)
        || issued.binding.resource_sha256 != installed_resource_sha256
    {
        return Err(SCOPE_MISMATCH);
    }
    require_sequence_session(borrowed)?;
    if borrowed.phase != PrivateToolLoanPhase::Active {
        return Err(if borrowed.phase == PrivateToolLoanPhase::Cancelled {
            "llm.workbench.private_tool.root_cancelled"
        } else {
            RELEASED
        });
    }
    if borrowed.cancelled_executions.contains(&pending.identity.execution_id) {
        return Err("llm.workbench.private_tool.execution_cancelled");
    }
    if pending.phase != PrivateToolAttemptPhase::Pending {
        return Err(LIFECYCLE);
    }
    if Instant::now() >= issued.expires {
        return Err(DEADLINE);
    }
    Ok(())
}

fn require_sequence_session(loan: &LoanState) -> Result<(), &'static str> {
    loan.session.as_ref().ok_or(SCOPE_MISMATCH)?.require_current()
}
