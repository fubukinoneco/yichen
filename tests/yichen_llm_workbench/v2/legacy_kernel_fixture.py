"""Shared fixtures retained by legacy kernel and current management tests."""

from __future__ import annotations
import traceback

import pytest

import core.yichen_llm_workbench.v2.kernel as kernel_module
from core.yichen_llm_workbench.contracts import JobRequest, Operation
from core.yichen_llm_workbench.providers import ProviderAbortResult
from core.yichen_llm_workbench.v2.contracts import (
    BudgetVector,
    StepOutcome,
    canonical_json_bytes,
)
from core.yichen_llm_workbench.v2.main_agent import ModelSafeProviderPrompt
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    ManagedProviderWire,
    ModelFacingTaskState,
    decode_managed_provider_generation_text,
    encode_managed_provider_generation_text,
    managed_provider_response_schema_sha256,
)
from core.yichen_llm_workbench.v2.steps import open_prepared_steps

from tests.yichen_llm_workbench.v2.test_tool_runtime_loop import (
    _multi_step_budget_policy as _multi_step_budget_policy,
)


def _capture_kernel(monkeypatch: pytest.MonkeyPatch) -> list[object]:
    captured: list[object] = []
    original = kernel_module.WorkbenchV2ProductionKernel.__init__

    def capture(self, *args, **kwargs):
        original(self, *args, **kwargs)
        captured.append(self)

    monkeypatch.setattr(
        kernel_module.WorkbenchV2ProductionKernel,
        "__init__",
        capture,
    )
    return captured


class _TerminalProvider:
    def __init__(
        self,
        output: dict[str, object] | list[object],
    ) -> None:
        self._output = output
        self.calls = 0

    def execute(self, _request, _model):
        index = self.calls
        self.calls += 1
        output = self._output[index] if isinstance(self._output, list) else self._output
        print("TERMINAL CALL", index, flush=True)
        try:
            return output(_request) if callable(output) else output
        except BaseException:
            traceback.print_exc()
            raise

    def abort(self) -> ProviderAbortResult:
        return ProviderAbortResult(
            provider_interrupted=False,
            resources_released=True,
            diagnostic="test provider already terminal",
        )

    def close(self) -> None:
        return None


def _measured_usage() -> dict[str, int]:
    values = dict.fromkeys(BudgetVector.model_fields, 0)
    values.update(input_tokens=2, output_tokens=1, total_tokens=3)
    return values


def _decode_test_managed_state(request: JobRequest) -> ModelFacingTaskState:
    """Decode exactly the lean business state presented to the provider."""

    if type(request) is not JobRequest or request.operation is not Operation.CHAT:
        raise AssertionError("test provider received a foreign managed request")
    messages = request.input.get("messages")
    if not isinstance(messages, list) or len(messages) not in {2, 4}:
        raise AssertionError("test provider managed messages are absent")
    wire = ManagedProviderWire(
        response_schema_sha256=managed_provider_response_schema_sha256(),
        # Corrections append the rejected answer and a user repair request.
        # The original two messages retain the canonical provider contract.
        messages=tuple(dict(message) for message in messages[:2]),
        parameters=dict(request.parameters),
    )
    if len(messages) == 4:
        for correction, role in zip(messages[2:], ("assistant", "user"), strict=True):
            if (
                not isinstance(correction, dict)
                or set(correction) != {"role", "content"}
                or correction.get("role") != role
                or not isinstance(correction.get("content"), str)
            ):
                raise AssertionError("test provider correction message is invalid")
    content = wire.messages[1]["content"]
    assert isinstance(content, str)
    state = ModelFacingTaskState.model_validate_json(content)
    assert canonical_json_bytes(state).decode("utf-8") == content
    return state


def _active_internal_prompt(kernel, execution_id: str) -> ModelSafeProviderPrompt:
    state = kernel.composition.b05_codec.read_fold(
        kernel.composition.lifecycle,
        execution_id,
    )
    [prepared] = open_prepared_steps(state)
    frozen = kernel._provider_binding.require_executor()._read_prompt(prepared)[1]
    return ModelSafeProviderPrompt.model_validate_json(
        frozen.serialized_prompt_utf8
    )


def _formal_test_managed_output(*, proposal_kind, proposal, progress, prompt=None):
    """Encode the same formal text payload a managed provider must return."""

    payload = {
        "schema_version": "1.0",
        "proposal_kind": proposal_kind,
        "proposal": proposal.model_dump(mode="json"),
        "progress": progress.model_dump(mode="json"),
        "step_outcome": StepOutcome.COMPLETED.value,
    }
    if prompt is None:
        model_payload = {"kind": proposal_kind, "proposal": payload["proposal"]}
        text = canonical_json_bytes(model_payload).decode("utf-8")
    else:
        text = encode_managed_provider_generation_text(
            proposal,
            prompt=prompt,
        )
    decoded = decode_managed_provider_generation_text(text, prompt=prompt)
    assert decoded["proposal_kind"] == proposal_kind
    assert decoded["proposal"] == payload["proposal"]
    assert decoded["step_outcome"] == StepOutcome.COMPLETED.value
    if proposal_kind == "progress":
        assert decoded["progress"] == payload["progress"]
    return {
        "data": {"text": text, "status": "completed"},
        "artifacts": [],
        "usage": _measured_usage(),
    }
