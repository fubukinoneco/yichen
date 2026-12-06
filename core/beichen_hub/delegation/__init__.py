"""Bounded LLM delegation primitives.

This package provides correlated all-settled invocations only. It does not add
autonomous planning, persistent child sessions, durable recovery, or confirmed
provider-side cancellation.
"""

from .contracts import (
    DelegationBatchId,
    DelegationBatchRequest,
    DelegationBatchSnapshot,
    DelegationBatchState,
    DelegationChildRequest,
    DelegationChildSnapshot,
    DelegationChildState,
    DelegationChildTaskId,
    DelegationCorrelation,
    DelegationError,
    DelegationInvocationOutput,
    DelegationWaitPolicy,
    MAX_DELEGATION_ERROR_DETAILS_BYTES,
    MAX_DELEGATION_METADATA_BYTES,
    MAX_DELEGATION_OUTPUT_BYTES,
    new_delegation_batch_id,
    new_delegation_child_task_id,
)
from .coordinator import (
    DelegationAbandoned,
    DelegationCoordinator,
    DelegationInvocation,
    DelegationInvocationError,
    DelegationInvoker,
    LLMGatewayDelegationInvoker,
)
from .repository import DelegationRepository, InMemoryDelegationRepository

__all__ = [
    "DelegationAbandoned",
    "DelegationBatchId",
    "DelegationBatchRequest",
    "DelegationBatchSnapshot",
    "DelegationBatchState",
    "DelegationChildRequest",
    "DelegationChildSnapshot",
    "DelegationChildState",
    "DelegationChildTaskId",
    "DelegationCoordinator",
    "DelegationCorrelation",
    "DelegationError",
    "DelegationInvocation",
    "DelegationInvocationError",
    "DelegationInvocationOutput",
    "DelegationInvoker",
    "DelegationRepository",
    "DelegationWaitPolicy",
    "InMemoryDelegationRepository",
    "LLMGatewayDelegationInvoker",
    "MAX_DELEGATION_ERROR_DETAILS_BYTES",
    "MAX_DELEGATION_METADATA_BYTES",
    "MAX_DELEGATION_OUTPUT_BYTES",
    "new_delegation_batch_id",
    "new_delegation_child_task_id",
]
