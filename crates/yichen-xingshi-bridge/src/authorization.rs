use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

use getrandom::fill;
use yichen_contracts::{
    ConfirmationBinding, ConfirmationRisk, ResourceIndexAuthorizationBatch,
    ResourceIndexAuthorizationConfirmRequest, ResourceIndexAuthorizationPlan,
    ResourceIndexAuthorizationPlanRequest,
};

use crate::PostgresXingshiResourceStore;

const PLAN_LIFETIME_MS: u64 = 600_000;
const BATCH_LIFETIME_MS: u64 = 86_400_000;
const MAX_PENDING_PLANS: usize = 32;

#[derive(Default)]
pub struct ResourceIndexAuthorizationPlanner {
    plans: Mutex<BTreeMap<String, PendingAuthorization>>,
}

struct PendingAuthorization {
    workspace_id: String,
    plan: ResourceIndexAuthorizationPlan,
}

impl ResourceIndexAuthorizationPlanner {
    pub fn plan(
        &self,
        request: ResourceIndexAuthorizationPlanRequest,
        workspace_id: &str,
        store: &PostgresXingshiResourceStore,
        now_unix_ms: u64,
    ) -> Result<ResourceIndexAuthorizationPlan, ResourceIndexAuthorizationError> {
        request.validate().map_err(|_| {
            authorization_error(ResourceIndexAuthorizationErrorKind::InvalidRequest)
        })?;
        if workspace_id.is_empty() || now_unix_ms == 0 {
            return Err(authorization_error(
                ResourceIndexAuthorizationErrorKind::InvalidRequest,
            ));
        }
        let resource_ids = if let Some(query) = &request.select_all_query {
            if query.workspace_id != workspace_id {
                return Err(authorization_error(
                    ResourceIndexAuthorizationErrorKind::ScopeMismatch,
                ));
            }
            store.resolve_resource_selection(query).map_err(|_| {
                authorization_error(ResourceIndexAuthorizationErrorKind::SelectionUnavailable)
            })?
        } else {
            store
                .verify_resource_ids(workspace_id, &request.resource_ids)
                .map_err(|_| {
                    authorization_error(ResourceIndexAuthorizationErrorKind::SelectionUnavailable)
                })?;
            request.resource_ids
        };
        let expires_at_unix_ms = now_unix_ms.checked_add(PLAN_LIFETIME_MS).ok_or_else(|| {
            authorization_error(ResourceIndexAuthorizationErrorKind::InvalidRequest)
        })?;
        let mut plans = self.plans.lock().map_err(|_| {
            authorization_error(ResourceIndexAuthorizationErrorKind::StateUnavailable)
        })?;
        plans.retain(|_, pending| pending.plan.expires_at_unix_ms > now_unix_ms);
        if plans.len() >= MAX_PENDING_PLANS {
            return Err(authorization_error(
                ResourceIndexAuthorizationErrorKind::CapacityReached,
            ));
        }
        let plan_id = unique_plan_id(&plans)?;
        let plan = ResourceIndexAuthorizationPlan {
            binding: ConfirmationBinding {
                plan_id: plan_id.clone(),
                plan_version: 1,
                target_type: "resource.index_authorization".to_owned(),
                target_id: plan_id.clone(),
                expected_revision: Some(1),
            },
            risk: ConfirmationRisk::Consequential,
            mode: request.mode,
            resource_ids,
            expires_at_unix_ms,
        };
        plan.validate().map_err(|_| {
            authorization_error(ResourceIndexAuthorizationErrorKind::InvalidRequest)
        })?;
        plans.insert(
            plan_id,
            PendingAuthorization {
                workspace_id: workspace_id.to_owned(),
                plan: plan.clone(),
            },
        );
        Ok(plan)
    }

    pub fn confirm(
        &self,
        request: &ResourceIndexAuthorizationConfirmRequest,
        workspace_id: &str,
        store: &PostgresXingshiResourceStore,
        now_unix_ms: u64,
    ) -> Result<ResourceIndexAuthorizationBatch, ResourceIndexAuthorizationError> {
        request.validate().map_err(|_| {
            authorization_error(ResourceIndexAuthorizationErrorKind::InvalidRequest)
        })?;
        let pending = self
            .plans
            .lock()
            .map_err(|_| {
                authorization_error(ResourceIndexAuthorizationErrorKind::StateUnavailable)
            })?
            .remove(&request.binding.plan_id)
            .ok_or_else(|| {
                authorization_error(ResourceIndexAuthorizationErrorKind::PlanUnavailable)
            })?;
        if pending.workspace_id != workspace_id {
            return Err(authorization_error(
                ResourceIndexAuthorizationErrorKind::ScopeMismatch,
            ));
        }
        if pending.plan.binding != request.binding {
            return Err(authorization_error(
                ResourceIndexAuthorizationErrorKind::BindingMismatch,
            ));
        }
        if pending.plan.expires_at_unix_ms <= now_unix_ms {
            return Err(authorization_error(
                ResourceIndexAuthorizationErrorKind::PlanExpired,
            ));
        }
        let expires_at_unix_ms = now_unix_ms.checked_add(BATCH_LIFETIME_MS).ok_or_else(|| {
            authorization_error(ResourceIndexAuthorizationErrorKind::InvalidRequest)
        })?;
        store
            .create_authorization_batch(
                &pending.plan.binding.plan_id,
                workspace_id,
                pending.plan.mode,
                &pending.plan.resource_ids,
                now_unix_ms,
                expires_at_unix_ms,
            )
            .map_err(|_| {
                authorization_error(ResourceIndexAuthorizationErrorKind::StorageUnavailable)
            })
    }

    pub fn clear(&self) -> Result<(), ResourceIndexAuthorizationError> {
        self.plans
            .lock()
            .map_err(|_| {
                authorization_error(ResourceIndexAuthorizationErrorKind::StateUnavailable)
            })?
            .clear();
        Ok(())
    }
}

fn unique_plan_id(
    plans: &BTreeMap<String, PendingAuthorization>,
) -> Result<String, ResourceIndexAuthorizationError> {
    for _ in 0..8 {
        let mut bytes = [0_u8; 16];
        fill(&mut bytes).map_err(|_| {
            authorization_error(ResourceIndexAuthorizationErrorKind::RandomUnavailable)
        })?;
        let suffix = bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let candidate = format!("resource-index-batch-{suffix}");
        if !plans.contains_key(&candidate) {
            return Ok(candidate);
        }
    }
    Err(authorization_error(
        ResourceIndexAuthorizationErrorKind::RandomUnavailable,
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceIndexAuthorizationErrorKind {
    InvalidRequest,
    ScopeMismatch,
    SelectionUnavailable,
    PlanUnavailable,
    PlanExpired,
    BindingMismatch,
    CapacityReached,
    StorageUnavailable,
    StateUnavailable,
    RandomUnavailable,
}

pub struct ResourceIndexAuthorizationError {
    kind: ResourceIndexAuthorizationErrorKind,
}

impl ResourceIndexAuthorizationError {
    #[must_use]
    pub const fn kind(&self) -> ResourceIndexAuthorizationErrorKind {
        self.kind
    }
}

impl fmt::Debug for ResourceIndexAuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResourceIndexAuthorizationError")
            .field("kind", &self.kind)
            .finish()
    }
}

impl fmt::Display for ResourceIndexAuthorizationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "YiChen resource index authorization error: {:?}",
            self.kind
        )
    }
}

impl std::error::Error for ResourceIndexAuthorizationError {}

const fn authorization_error(
    kind: ResourceIndexAuthorizationErrorKind,
) -> ResourceIndexAuthorizationError {
    ResourceIndexAuthorizationError { kind }
}
