use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::identity::{BrowserServiceLeaseRef, BrowserServicePageRef};
use super::validation::{MAX_BROWSER_SERVICE_PAGES, validate_unix_ms};
use crate::ContractValidationError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceAcquireIntent {
    StructuredReading,
    VisualVerification,
    ManagedRecipe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceDisposition {
    Succeeded,
    AuthenticationRequired,
    UserAuthorizationRequired,
    AccessChallenge,
    AutomationProhibited,
    RecipeNotConfigured,
    SitePolicyDenied,
    NetworkPolicyDenied,
    FinancialPolicyDenied,
    StaleGeneration,
    LeaseExpired,
    Cancelled,
    TimedOut,
    BackendUnavailable,
    OutcomeUnknown,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceSitePolicyState {
    NotEvaluated,
    Allowed,
    ObserveOnly,
    UserActionRequired,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceAccessSnapshot {
    pub authentication_state: super::page::BrowserServiceAuthenticationState,
    pub site_policy_state: BrowserServiceSitePolicyState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceReleaseReason {
    CallerFinished,
    OperationCancelled,
    CallerFinalizing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceLeaseSnapshot {
    pub lease: BrowserServiceLeaseRef,
    pub pages: Vec<BrowserServicePageRef>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub expires_at_unix_ms: u64,
}

impl BrowserServiceLeaseSnapshot {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.lease.validate()?;
        if self.pages.len() > MAX_BROWSER_SERVICE_PAGES {
            return Err(ContractValidationError::new(
                "pages",
                "has too many entries",
            ));
        }
        let mut unique = BTreeSet::new();
        for page in &self.pages {
            page.validate()?;
            if !unique.insert(page) {
                return Err(ContractValidationError::new("pages", "contains duplicates"));
            }
        }
        validate_unix_ms("expires_at_unix_ms", self.expires_at_unix_ms)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(rename_all = "snake_case")]
pub enum BrowserServiceCleanupDisposition {
    Released,
    AlreadyReleased,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(export))]
#[serde(deny_unknown_fields)]
pub struct BrowserServiceCleanupReceipt {
    pub lease: BrowserServiceLeaseRef,
    pub disposition: BrowserServiceCleanupDisposition,
    pub closed_pages: Vec<BrowserServicePageRef>,
    #[cfg_attr(feature = "typescript", ts(type = "number"))]
    pub completed_at_unix_ms: u64,
}

impl BrowserServiceCleanupReceipt {
    pub fn validate(&self) -> Result<(), ContractValidationError> {
        self.lease.validate()?;
        if self.closed_pages.len() > MAX_BROWSER_SERVICE_PAGES {
            return Err(ContractValidationError::new(
                "closed_pages",
                "has too many entries",
            ));
        }
        let mut unique = BTreeSet::new();
        for page in &self.closed_pages {
            page.validate()?;
            if !unique.insert(page) {
                return Err(ContractValidationError::new(
                    "closed_pages",
                    "contains duplicates",
                ));
            }
        }
        validate_unix_ms("completed_at_unix_ms", self.completed_at_unix_ms)
    }
}
