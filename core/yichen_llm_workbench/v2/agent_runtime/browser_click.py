"""Read-only recovery facts for an exact conversation sidebar click."""

from collections.abc import Mapping
from dataclasses import dataclass

from ..browser_service_transport import _CONVERSATION_BROWSER_HANDLERS
from ..contracts import ToolAttemptState
from ..managed_package_declarations import BROWSER_SERVICE_HOST_AUTHORITY_REF
from ..measurements import MeasurementSourceKind
from ..task_runtime_state import RuntimeAttemptToken


BROWSER_CLICK_OUTCOME_UNKNOWN = "llm.interactive.browser_click_outcome_unknown"


@dataclass(slots=True)
class BrowserClickRecovery:
    token: RuntimeAttemptToken
    reservation: int
    host_ended: bool = False
    queue_held: bool = False
    delivery_closed: bool = False

    def unconfirmed_result(self):
        return {
            "status": "outcome_unknown",
            "outcome_known": False,
            "message": "The original click result could not be confirmed. Do not repeat that click automatically.",
        }


def is_sidebar_click(descriptor_ref, arguments):
    action = arguments.get("action")
    return (_CONVERSATION_BROWSER_HANDLERS.get(descriptor_ref) == "browser_service.act"
            and isinstance(action, Mapping) and action.get("kind") == "click")


def click_receipt(result, token):
    """The read must come from the original tool runtime, not its model-facing projection."""
    request = None if result is None else result.request
    outcome = None if result is None else result.outcome
    if (outcome is None or request is None or result.dispatched
            or (request.execution_id, request.owner_epoch, request.attempt_ref)
            != (token.execution_id, token.owner_epoch, token.attempt_id)
            or outcome.attempt_ref != token.attempt_id
            or not is_sidebar_click(request.descriptor_ref, request.arguments)):
        return None
    return outcome


def terminal_unknown_click(outcome):
    # "operation_in_progress", absent and local transport errors do not have
    # a typed BrowserService completion receipt with this domain result.
    if (outcome.state is not ToolAttemptState.OUTCOME_UNKNOWN or outcome.outcome_known
            or outcome.error is None or outcome.error.code != "browser_service.outcome_unknown"
            or outcome.receipt_ref is None):
        return False
    result = outcome.payload.get("outcome") if isinstance(outcome.payload, Mapping) else None
    data = result.get("data") if isinstance(result, Mapping) and result.get("status") == "succeeded" else None
    context = data.get("context") if isinstance(data, Mapping) else None
    return (isinstance(context, Mapping) and context.get("disposition") == "outcome_unknown"
            and context.get("outcome_known") is False and context.get("receipt_ref") == outcome.receipt_ref
            and any(measurement.source_kind is MeasurementSourceKind.PACKAGE_HOST_RECEIPT
                    and measurement.authority_ref == BROWSER_SERVICE_HOST_AUTHORITY_REF
                    and measurement.source_receipt_ref == outcome.receipt_ref
                    for measurement in outcome.measurement_provenance))
