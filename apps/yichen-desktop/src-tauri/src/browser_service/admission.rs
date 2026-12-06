use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};

use yichen_contracts::{
    BrowserServiceCallerAuthorityRef, BrowserServiceDisposition, BrowserServiceOperationCorrelationRef,
};
#[cfg(test)]
use yichen_contracts::BrowserServiceGeneration;

use super::conversation_scope::{ConversationBrowserScope, is_conversation_browser_namespace};
use crate::ipc;

pub(crate) const BEICHEN_BROWSER_NAMESPACE: &str = "module.beichen.browser_service";
pub(crate) const BEICHEN_WORKBENCH_BROWSER_NAMESPACE: &str =
    "llm.workbench.beichen.browser_service";

/// One exact BrowserService command capability. This is deliberately local to
/// the host and is never decoded from a transport payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserServiceCommandSlice {
    Acquire,
    Release,
    Status,
    Reconcile,
    Cancel,
    Open,
    Close,
    Navigate,
    Refresh,
    Wait,
    Observe,
    Find,
    Act,
    Capture,
    DomSourceFragment,
    Extract,
}

/// A local adapter can narrow one invocation's lifetime without changing its lease owner.
#[derive(Clone)]
pub(super) struct BrowserInvocationFence {
    deadline_unix_ms: u64,
    is_current: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl BrowserInvocationFence {
    pub(super) fn new(deadline_unix_ms: u64, is_current: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self { deadline_unix_ms, is_current: Arc::new(is_current) }
    }

    fn check(&self) -> Result<(), BrowserServiceDisposition> {
        if !(self.is_current)() {
            return Err(BrowserServiceDisposition::Cancelled);
        }
        let now = ipc::unix_time_ms().map_err(|_| BrowserServiceDisposition::BackendUnavailable)?;
        if now >= self.deadline_unix_ms {
            return Err(BrowserServiceDisposition::TimedOut);
        }
        Ok(())
    }
}

/// Caller identity already authenticated by a local adapter. This value is
/// process-local and cannot be decoded from a BrowserService request.
pub(crate) struct BrowserServiceAuthenticatedCaller {
    caller: BrowserServiceCallerAuthorityRef,
    conversation_scope: Option<ConversationBrowserScope>,
    invocation_fence: Option<BrowserInvocationFence>,
}

impl BrowserServiceAuthenticatedCaller {
    /// Binds a claim only after the local adapter authenticated its upstream
    /// authority. Wire handlers must never call this constructor directly.
    pub(crate) fn from_local_adapter(
        caller: BrowserServiceCallerAuthorityRef,
    ) -> Result<Self, &'static str> {
        caller
            .validate()
            .map_err(|_| "browser_service.authenticated_caller_invalid")?;
        if is_conversation_browser_namespace(&caller.authority_namespace) {
            return Err("browser_service.conversation_scope_required");
        }
        Ok(Self { caller, conversation_scope: None, invocation_fence: None })
    }

    pub(crate) fn from_conversation_adapter(
        scope: ConversationBrowserScope,
        correlation_ref: BrowserServiceOperationCorrelationRef,
    ) -> Result<Self, &'static str> {
        let caller = scope.claim(correlation_ref)?;
        caller.validate().map_err(|_| "browser_service.authenticated_caller_invalid")?;
        Ok(Self { caller, conversation_scope: Some(scope), invocation_fence: None })
    }

    pub(super) fn with_invocation_fence(mut self, fence: BrowserInvocationFence) -> Self {
        self.invocation_fence = Some(fence);
        self
    }

    pub(crate) fn with_callback_lifetime(
        self,
        deadline_unix_ms: u64,
        is_current: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.with_invocation_fence(BrowserInvocationFence::new(deadline_unix_ms, is_current))
    }

    pub(super) fn conversation_scope(&self) -> Option<&ConversationBrowserScope> {
        self.conversation_scope.as_ref()
    }

    /// Exposes the already-authenticated claim to the crate-local standard
    /// tool port while keeping the authority value non-wire and non-clonable.
    pub(crate) fn claim(&self) -> &BrowserServiceCallerAuthorityRef {
        &self.caller
    }

    #[cfg(test)]
    pub(super) fn from_test_parts(
        authority_namespace: impl Into<String>,
        subject_ref: impl Into<String>,
        correlation_ref: impl Into<String>,
        generation: u64,
    ) -> Result<Self, &'static str> {
        let caller = BrowserServiceCallerAuthorityRef {
            authority_namespace: authority_namespace.into(),
            subject_ref: subject_ref.into(),
            correlation_ref: BrowserServiceOperationCorrelationRef::new(correlation_ref.into())
                .map_err(|_| "browser_service.authenticated_caller_invalid")?,
            generation: BrowserServiceGeneration::new(generation)
                .map_err(|_| "browser_service.authenticated_caller_invalid")?,
        };
        Self::from_local_adapter(caller)
    }
}

/// Process-local authority issued by one live BrowserService host runtime.
/// Private fields and the host-owned weak seal make it non-wire and prevent
/// reuse after a host/person runtime transition.
pub(crate) struct BrowserServiceHostAuthorization {
    host_seal: Weak<()>,
    caller: BrowserServiceCallerAuthorityRef,
    command_slice: BrowserServiceCommandSlice,
    conversation_scope: Option<ConversationBrowserScope>,
    invocation_fence: Option<BrowserInvocationFence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BrowserServiceAdmissionError {
    InvalidCallerClaim,
    ForeignOrExpiredHost,
    CallerMismatch,
    CommandSliceMismatch,
}

pub(crate) struct BrowserServiceAdmittedCaller {
    caller: BrowserServiceCallerAuthorityRef,
    conversation_scope: Option<ConversationBrowserScope>,
    invocation_fence: Option<BrowserInvocationFence>,
}

impl BrowserServiceAdmittedCaller {
    pub(super) fn claim(&self) -> &BrowserServiceCallerAuthorityRef {
        &self.caller
    }

    pub(crate) fn is_beichen_controlled(&self) -> bool {
        is_beichen_browser_namespace(&self.caller.authority_namespace)
    }

    pub(super) fn conversation_scope(&self) -> Option<&ConversationBrowserScope> {
        self.conversation_scope.as_ref()
    }

    pub(super) fn check_invocation(&self) -> Result<(), BrowserServiceDisposition> {
        self.invocation_fence.as_ref().map_or(Ok(()), BrowserInvocationFence::check)
    }

    pub(super) fn check_operation(&self, cancelled: &AtomicBool) -> Result<(), BrowserServiceDisposition> {
        if cancelled.load(Ordering::Acquire) {
            return Err(BrowserServiceDisposition::Cancelled);
        }
        self.check_invocation()
    }
}

pub(crate) fn is_beichen_browser_namespace(namespace: &str) -> bool {
    matches!(namespace, BEICHEN_BROWSER_NAMESPACE | BEICHEN_WORKBENCH_BROWSER_NAMESPACE)
}

#[derive(Default)]
pub(super) struct BrowserServiceAdmissionIssuer {
    host_seal: Arc<()>,
}

impl BrowserServiceAdmissionIssuer {
    pub(super) fn issue(
        &self,
        caller: BrowserServiceAuthenticatedCaller,
        command_slice: BrowserServiceCommandSlice,
    ) -> BrowserServiceHostAuthorization {
        BrowserServiceHostAuthorization {
            host_seal: Arc::downgrade(&self.host_seal),
            caller: caller.caller,
            command_slice,
            conversation_scope: caller.conversation_scope,
            invocation_fence: caller.invocation_fence,
        }
    }

    pub(super) fn admit(
        &self,
        authorization: &BrowserServiceHostAuthorization,
        caller_claim: &BrowserServiceCallerAuthorityRef,
        command_slice: BrowserServiceCommandSlice,
    ) -> Result<BrowserServiceAdmittedCaller, BrowserServiceAdmissionError> {
        caller_claim
            .validate()
            .map_err(|_| BrowserServiceAdmissionError::InvalidCallerClaim)?;
        let Some(host_seal) = authorization.host_seal.upgrade() else {
            return Err(BrowserServiceAdmissionError::ForeignOrExpiredHost);
        };
        if !Arc::ptr_eq(&host_seal, &self.host_seal) {
            return Err(BrowserServiceAdmissionError::ForeignOrExpiredHost);
        }
        if authorization.caller != *caller_claim {
            return Err(BrowserServiceAdmissionError::CallerMismatch);
        }
        if authorization.command_slice != command_slice {
            return Err(BrowserServiceAdmissionError::CommandSliceMismatch);
        }
        Ok(BrowserServiceAdmittedCaller {
            caller: authorization.caller.clone(),
            conversation_scope: authorization.conversation_scope.clone(),
            invocation_fence: authorization.invocation_fence.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_native_beichen_namespaces_use_controlled_browser_quota() {
        for namespace in [BEICHEN_BROWSER_NAMESPACE, BEICHEN_WORKBENCH_BROWSER_NAMESPACE] {
            assert!(is_beichen_browser_namespace(namespace));
        }
        for namespace in ["module.browser", "llm.workbench.browser_service", "module.beichen.remote", "beichen"] {
            assert!(!is_beichen_browser_namespace(namespace));
        }
    }

    fn authenticated(
        namespace: &str,
        subject: &str,
        correlation: &str,
        generation: u64,
    ) -> BrowserServiceAuthenticatedCaller {
        BrowserServiceAuthenticatedCaller::from_test_parts(
            namespace,
            subject,
            correlation,
            generation,
        )
        .expect("valid authenticated caller")
    }

    fn claim(
        namespace: &str,
        subject: &str,
        correlation: &str,
        generation: u64,
    ) -> BrowserServiceCallerAuthorityRef {
        authenticated(namespace, subject, correlation, generation).caller
    }

    #[test]
    fn authenticated_caller_is_admitted_for_its_exact_command_slice() {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authorization = issuer.issue(
            authenticated("caller.service", "subject-a", "operation-a", 3),
            BrowserServiceCommandSlice::Acquire,
        );

        let admitted = issuer
            .admit(
                &authorization,
                &claim("caller.service", "subject-a", "operation-a", 3),
                BrowserServiceCommandSlice::Acquire,
            )
            .expect("admitted");
        assert_eq!(admitted.claim().subject_ref, "subject-a");
    }

    #[test]
    fn local_adapter_seam_rejects_an_invalid_wire_claim() {
        let mut caller = claim("caller.service", "subject-a", "operation-a", 3);
        caller.authority_namespace = "caller/service".to_owned();
        assert!(BrowserServiceAuthenticatedCaller::from_local_adapter(caller).is_err());
    }

    #[test]
    fn wire_claim_cannot_rebind_foreign_host_authorization() {
        let first = BrowserServiceAdmissionIssuer::default();
        let second = BrowserServiceAdmissionIssuer::default();
        let authorization = first.issue(
            authenticated("caller.service", "subject-a", "operation-a", 3),
            BrowserServiceCommandSlice::Acquire,
        );
        let encoded = serde_json::to_vec(&claim("caller.service", "subject-a", "operation-a", 3))
            .expect("encode wire claim");
        let decoded = serde_json::from_slice(&encoded).expect("decode wire claim");

        assert!(matches!(
            second.admit(
                &authorization,
                &decoded,
                BrowserServiceCommandSlice::Acquire,
            ),
            Err(BrowserServiceAdmissionError::ForeignOrExpiredHost)
        ));
    }

    #[test]
    fn caller_identity_and_generation_must_match_the_local_authority() {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authorization = issuer.issue(
            authenticated("caller.service", "subject-a", "operation-a", 3),
            BrowserServiceCommandSlice::Acquire,
        );
        for forged in [
            claim("other.service", "subject-a", "operation-a", 3),
            claim("caller.service", "subject-b", "operation-a", 3),
            claim("caller.service", "subject-a", "operation-b", 3),
            claim("caller.service", "subject-a", "operation-a", 4),
        ] {
            assert!(matches!(
                issuer.admit(&authorization, &forged, BrowserServiceCommandSlice::Acquire,),
                Err(BrowserServiceAdmissionError::CallerMismatch)
            ));
        }
    }

    #[test]
    fn command_slice_cannot_be_widened_by_the_wire_request() {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authorization = issuer.issue(
            authenticated("caller.service", "subject-a", "operation-a", 3),
            BrowserServiceCommandSlice::Acquire,
        );

        assert!(matches!(
            issuer.admit(
                &authorization,
                &claim("caller.service", "subject-a", "operation-a", 3),
                BrowserServiceCommandSlice::Release,
            ),
            Err(BrowserServiceAdmissionError::CommandSliceMismatch)
        ));
    }

    #[test]
    fn invocation_fence_survives_exact_admission_without_replacing_operation_cancel() {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let current = Arc::new(AtomicBool::new(true));
        let witness = Arc::clone(&current);
        let admit = |operation, fence| {
            let caller = authenticated("caller.service", "subject-a", operation, 3);
            let claim = caller.claim().clone();
            let caller = if let Some(fence) = fence { caller.with_invocation_fence(fence) } else { caller };
            let authorization = issuer.issue(caller, BrowserServiceCommandSlice::Navigate);
            issuer.admit(&authorization, &claim, BrowserServiceCommandSlice::Navigate).unwrap()
        };
        let fence = BrowserInvocationFence::new(u64::MAX, move || witness.load(Ordering::Acquire));
        let first = admit("operation-a", Some(fence.clone()));
        let sibling = admit("operation-b", Some(fence));
        let unrelated = admit("operation-c", None);
        let stopped = AtomicBool::new(true);
        let running = AtomicBool::new(false);
        assert_eq!(first.check_operation(&stopped), Err(BrowserServiceDisposition::Cancelled));
        assert_eq!(sibling.check_operation(&running), Ok(()));
        current.store(false, Ordering::Release);
        assert_eq!(first.check_operation(&running), Err(BrowserServiceDisposition::Cancelled));
        assert_eq!(sibling.check_operation(&running), Err(BrowserServiceDisposition::Cancelled));
        assert_eq!(unrelated.check_operation(&running), Ok(()));

        let expired = admit("operation-d", Some(BrowserInvocationFence::new(1, || true)));
        assert_eq!(expired.check_operation(&running), Err(BrowserServiceDisposition::TimedOut));
    }
}
