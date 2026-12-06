"""Detect exact repeated Workbench tool calls that make no visible progress."""

from ..contracts import canonical_sha256


_PENDING = {"accepted", "awaiting_child", "in_progress", "pending", "queued", "running", "waiting", "working"}


class ToolLoopGuard:
    def __init__(self) -> None:
        self.reset()

    def reset(self) -> None:
        self._last: tuple[str, str, str] | None = None
        self._matches = 0
        self.review_requested = False

    @staticmethod
    def identity(call) -> tuple[str, str]:
        return call.descriptor_ref, canonical_sha256(call.arguments)

    def stalled(self, operation: tuple[str, str]) -> bool:
        return self._matches >= 2 and self._last is not None and self._last[:2] == operation

    def observe(self, operation: tuple[str, str], output) -> None:
        if isinstance(output, dict) and output.get("surface") == "model" and "outcome_known" in output:
            payload = output.get("result")
            statuses = (output.get("status"),)
            if isinstance(payload, dict):
                statuses += (payload.get("state"), payload.get("status"), payload.get("outcome"))
            if output["outcome_known"] is not True or any(isinstance(status, str) and status in _PENDING for status in statuses):
                self.reset()
                return
            # Projection references identify receipts, not the operation's business result.
            output = {key: value for key, value in output.items() if key != "result_ref"}
        observation = (*operation, canonical_sha256(output))
        self._matches = self._matches + 1 if self._last == observation else 1
        self._last = observation
        self.review_requested = False
