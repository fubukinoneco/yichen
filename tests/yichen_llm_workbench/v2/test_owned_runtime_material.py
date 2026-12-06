from __future__ import annotations

import threading
from types import SimpleNamespace

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2 import child_runtime as child
from core.yichen_llm_workbench.v2 import provider_runtime as provider
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes, canonical_sha256
from core.yichen_llm_workbench.v2.generated_digests import _DigestCreation
from core.yichen_llm_workbench.v2.store import store as storage


def _terminal_values():
    return dict(
        receipt_ref="terminal-1",
        identity=provider.ProviderAttemptIdentity.create(
            execution_id="task-1", step_id="step-1", attempt_id="attempt-1",
        ),
        provider_request_sha256="a" * 64,
        effect_claim_sha256="b" * 64,
        state="outcome_unknown",
        outcome_kind=provider.ProviderOutcomeKind.OUTCOME_UNKNOWN,
        result_artifact=None,
        failure=None,
        result_durable_fact_sha256=None,
        physical_start_fact_sha256="c" * 64,
        terminal_at_unix_ms=100,
    )


@pytest.mark.parametrize("kind", ("child", "terminal"))
def test_runtime_material_generates_one_digest_and_checks_cold_input(kind, monkeypatch):
    if kind == "child":
        module, model, digest_field = child, child._ChildRuntimeIdentity, "identity_sha256"
        values = dict(execution_id="task-1", assignment_id="child-1", generation=1)
        expected_keys = set(values)
    else:
        module, model, digest_field = provider, provider.ProviderAttemptTerminalReceipt, "receipt_sha256"
        values = _terminal_values()
        expected_keys = set(values) | {"schema_version"}
    calls = []

    def counted(value):
        if isinstance(value, dict) and set(value) == expected_keys:
            calls.append(1)
        return canonical_sha256(value)

    with monkeypatch.context() as patch:
        patch.setattr(module, "canonical_sha256", counted)
        result = model.create(**values)
    assert calls == [1]
    assert model.model_validate_json(canonical_json_bytes(result)) == result
    payload = result.model_dump(mode="json")
    assert payload[digest_field] == canonical_sha256({
        name: value for name, value in payload.items() if name != digest_field
    })
    payload[digest_field] = "f" * 64
    for context in (None, _DigestCreation(result, frozenset({digest_field}))):
        with pytest.raises(ValidationError, match="digest"):
            model.model_validate_json(canonical_json_bytes(payload), context=context)


def test_single_digest_does_not_skip_terminal_semantics():
    values = _terminal_values()
    values["physical_start_fact_sha256"] = None
    with pytest.raises(ValidationError, match="physical-start"):
        provider.ProviderAttemptTerminalReceipt.create(**values)
    with pytest.raises(ValidationError):
        child._ChildRuntimeIdentity.create(
            execution_id="task-1", assignment_id="child-1", generation=0,
        )


def test_child_identity_is_owned_by_epoch_assignment_generation_and_retirement(tmp_path, monkeypatch):
    epoch = object.__new__(storage._LiveRuntimeEpoch)
    epoch._condition = threading.Condition()
    epoch._closing = epoch._poisoned = False
    epoch._owner_request = SimpleNamespace(owner_ref=lambda: epoch)
    epoch._startup_lock = SimpleNamespace(is_held=True)
    epoch._state_lock = threading.RLock()
    epoch._ledger_states = {}
    epoch._task_values = {}
    epoch._task_revisions = {}
    epoch._retired_tasks = set()
    epoch._artifact_bytes = {}
    store = object.__new__(storage.TaskExecutionStore)
    store.data_root = tmp_path
    monkeypatch.setattr(storage, "_active_live_epoch_for_root", lambda _root: epoch)

    def identity(execution="task-1", assignment="child-1", generation=1):
        return child._owned_child_runtime_identity(
            store, execution_id=execution, assignment_id=assignment,
            generation=generation,
        )

    first = identity()
    for _ in range(20):
        assert identity() is first
    assert identity(assignment="child-2") is not first
    assert identity(execution="task-2") is not first
    second_generation = identity(generation=2)
    assert second_generation is not first
    assert identity(generation=2) is second_generation
    assert len([key for key in epoch._task_values if key[:2] == (
        "task-1", "child-runtime-identity:child-1",
    )]) == 1
    with pytest.raises(child.ChildRuntimeBindingError):
        identity(generation=True)
    epoch.invalidate_task_values("task-1", include_immutable=True)
    assert not any(key[0] == "task-1" for key in epoch._task_values)
    assert identity() is not first
    assert not any(key[0] == "task-1" for key in epoch._task_values)
