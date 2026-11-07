use std::sync::{Arc, Weak};

use yichen_contracts::BrowserServiceCallerAuthorityRef;
#[cfg(test)]
use yichen_contracts::{BrowserServiceGeneration, BrowserServiceOperationCorrelationRef};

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

/// Caller identity already authenticated by a local adapter. This value is
/// process-local and cannot be decoded from a BrowserService request.
pub(crate) struct BrowserServiceAuthenticatedCaller {
    caller: BrowserServiceCallerAuthorityRef,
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
        Ok(Self { caller })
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum BrowserServiceAdmissionError {
    InvalidCallerClaim,
    ForeignOrExpiredHost,
    CallerMismatch,
    CommandSliceMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BrowserServiceAdmittedCaller {
    caller: BrowserServiceCallerAuthorityRef,
}

impl BrowserServiceAdmittedCaller {
    pub(super) fn claim(&self) -> &BrowserServiceCallerAuthorityRef {
        &self.caller
    }

    pub(crate) fn is_beichen_controlled(&self) -> bool {
        is_beichen_browser_namespace(&self.caller.authority_namespace)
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

        assert_eq!(
            second.admit(
                &authorization,
                &decoded,
                BrowserServiceCommandSlice::Acquire,
            ),
            Err(BrowserServiceAdmissionError::ForeignOrExpiredHost)
        );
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
            assert_eq!(
                issuer.admit(&authorization, &forged, BrowserServiceCommandSlice::Acquire,),
                Err(BrowserServiceAdmissionError::CallerMismatch)
            );
        }
    }

    #[test]
    fn command_slice_cannot_be_widened_by_the_wire_request() {
        let issuer = BrowserServiceAdmissionIssuer::default();
        let authorization = issuer.issue(
            authenticated("caller.service", "subject-a", "operation-a", 3),
            BrowserServiceCommandSlice::Acquire,
        );

        assert_eq!(
            issuer.admit(
                &authorization,
                &claim("caller.service", "subject-a", "operation-a", 3),
                BrowserServiceCommandSlice::Release,
            ),
            Err(BrowserServiceAdmissionError::CommandSliceMismatch)
        );
    }
}
