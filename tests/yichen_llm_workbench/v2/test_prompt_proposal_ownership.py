from __future__ import annotations

import json

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.v2 import managed_provider_wire as wire
from core.yichen_llm_workbench.v2 import provider_runtime as runtime
from core.yichen_llm_workbench.v2 import provider_work_products as products
from core.yichen_llm_workbench.v2.contracts import _thaw_json_containers, canonical_json_bytes
from core.yichen_llm_workbench.v2.main_agent import (
    ModelSafeContextProjection, _AcceptedModelSafeWorkingGroup,
)
from core.yichen_llm_workbench.v2.provider_media import ManagedProviderTextInput
from tests.yichen_llm_workbench.v2.test_managed_provider_generation import _prompt
from tests.yichen_llm_workbench.v2.test_provider_runtime import _dispatch


def test_measurement_base_reuses_history_but_binds_actual_dispatch_material(monkeypatch):
    prompt = _prompt(with_history=True)
    content = "actual dispatch file"
    task_file = prompt.task_files[0].model_copy(update={
        "media_type": "text/plain", "name": "input.txt", "size_bytes": len(content),
    })
    prompt = prompt.model_copy(update={"task_files": (task_file,)})
    base = wire._model_facing_task_state_from_accepted_prompt(prompt)
    material = (ManagedProviderTextInput(
        source_scope="task-file", public_ref=task_file.file_ref,
        media_type="text/plain", display_name="input.txt", content=content,
    ),)
    actual = wire._model_facing_task_state_from_accepted_prompt(prompt, managed_text_inputs=material)
    assert actual.history is base.history
    assert actual.task_files[0].content == content
    assert base.task_files[0].content is None
    assert wire._model_facing_task_state_from_accepted_prompt(prompt) is base

    def no_reparse(*args, **kwargs):
        pytest.fail("generated typed task state was parsed again")

    with monkeypatch.context() as patch:
        patch.setattr(wire.ModelFacingTaskState, "model_validate_json", no_reparse)
        built = wire._build_wire_from_accepted_prompt(
            prompt, media_asset_ids=("actual-image",), managed_text_inputs=material,
        )
    parts = built.messages[1]["content"]
    assert parts[1]["asset_id"] == "actual-image"
    assert json.loads(parts[0]["text"])["task_files"][0]["content"] == content
    assert wire.ManagedProviderWire.model_validate_json(canonical_json_bytes(built)) == built


def test_history_entries_follow_accepted_group_owner_across_prompts():
    prompt = _prompt(with_history=True)
    context = prompt.context_projection
    owners = tuple(_AcceptedModelSafeWorkingGroup(content=_thaw_json_containers(group))
                   for group in context.working_call_result_groups)
    values = context.model_dump(mode="python", exclude={"working_call_result_groups"})
    first_context = ModelSafeContextProjection._from_accepted_groups(groups=owners, **values)
    second_context = ModelSafeContextProjection._from_accepted_groups(groups=owners, **values)
    first = wire._model_facing_task_state_from_accepted_prompt(
        prompt.model_copy(update={"context_projection": first_context}),
    )
    second = wire._model_facing_task_state_from_accepted_prompt(
        prompt.model_copy(update={"context_projection": second_context}),
    )
    assert all(a is b for a, b in zip(first.history, second.history, strict=True))


def test_typed_decoder_keeps_one_progress_owner_and_external_rejection():
    payload = wire.accept_managed_provider_generation_text(
        '{"kind":"progress","proposal":{"summary":"Accepted."}}',
    )
    assert payload.proposal is payload.progress
    assert wire.decode_managed_provider_generation_text(
        '{"kind":"progress","proposal":{"summary":"Accepted."}}',
    ) == payload.model_dump(mode="json")
    for invalid in (
        '{"kind":"progress","kind":"terminal","proposal":{}}',
        '{"kind":"progress","proposal":{"summary":"x","tool_call":{"arguments":{"x":NaN}}}}',
        '{"kind":"progress","proposal":{"summary":"x","unreviewed_default":null}}',
    ):
        with pytest.raises(wire.ManagedProviderWireError):
            wire.accept_managed_provider_generation_text(invalid)
    incomplete = payload.model_dump(mode="json")
    incomplete["proposal"].pop("schema_version")
    with pytest.raises(wire.ManagedProviderWireError, match="explicitly"):
        wire._accept_canonical_payload(incomplete)


def _envelope_fields():
    return dict(
        identity=runtime.ProviderAttemptIdentity.create(
            execution_id="execution:owned", step_id="step:owned", attempt_id="attempt:owned",
        ),
        provider_request_sha256="a" * 64,
        prompt_sha256="b" * 64,
        private_route_fingerprint="c" * 64,
        outcome_kind="succeeded",
        failure=None,
        completed_at_unix_ms=1,
    )


def test_provider_envelope_keeps_exact_payload_owner_and_one_digest(monkeypatch):
    payload = wire.accept_managed_provider_generation_text(
        '{"kind":"progress","proposal":{"summary":"Accepted."}}',
    )
    owned = runtime._AcceptedManagedProviderOutput(payload=payload)
    fields = _envelope_fields()
    digests = []
    calculate = runtime.canonical_sha256

    def capture_digest(value):
        digests.append(value)
        return calculate(value)

    with monkeypatch.context() as patch:
        patch.setattr(runtime, "canonical_sha256", capture_digest)
        envelope = runtime.ProviderCanonicalResultEnvelope.create(
            **fields, provider_output=owned,
        )
    assert len(digests) == 1
    assert envelope.provider_output is owned.canonical
    assert envelope.provider_output["data"] is wire._accepted_payload_json(payload)
    assert envelope.accepted_managed_payload() is payload
    raw = runtime.ProviderCanonicalResultEnvelope.create(
        **fields, provider_output={"data": payload.model_dump(mode="json"), "artifacts": []},
    )
    encoded = canonical_json_bytes(envelope)
    assert encoded == canonical_json_bytes(raw)
    cold = runtime.ProviderCanonicalResultEnvelope.model_validate_json(encoded)
    assert "_accepted_managed_payload" not in cold.__dict__
    assert cold.accepted_managed_payload() is not payload
    assert cold.accepted_managed_payload() == payload
    assert canonical_json_bytes(cold) == encoded


def test_provider_envelope_owner_does_not_bypass_raw_or_cold_validation():
    payload = wire.accept_managed_provider_generation_text(
        '{"kind":"progress","proposal":{"summary":"Accepted."}}',
    )
    with pytest.raises(ValueError, match="accepted managed payload"):
        runtime._AcceptedManagedProviderOutput(
            payload=type(payload).model_construct(**payload.model_dump(mode="python")),
        )
    with pytest.raises(ValueError, match="accepted managed payload"):
        runtime._AcceptedManagedProviderOutput(payload=payload.model_copy())
    fields = _envelope_fields()
    with pytest.raises(ValidationError):
        runtime.ProviderCanonicalResultEnvelope.create(
            **fields, provider_output={"data": {"unsupported": object()}},
        )
    envelope = runtime.ProviderCanonicalResultEnvelope.create(
        **fields, provider_output=runtime._AcceptedManagedProviderOutput(payload=payload),
    )
    raw = envelope.model_dump(mode="json")
    raw["completed_at_unix_ms"] += 1
    with pytest.raises(ValidationError, match="digest conflicts"):
        runtime.ProviderCanonicalResultEnvelope.model_validate_json(json.dumps(raw))
    with pytest.raises(ValidationError, match="failure facts conflict"):
        runtime.ProviderCanonicalResultEnvelope.create(
            **{**fields, "outcome_kind": "failed"},
            provider_output=runtime._AcceptedManagedProviderOutput(payload=payload),
        )


@pytest.mark.parametrize("outcome", ("failed", "cancelled"))
def test_unsuccessful_provider_envelope_drops_owned_output(outcome):
    payload = wire.accept_managed_provider_generation_text(
        '{"kind":"progress","proposal":{"summary":"Accepted."}}',
    )
    fields = {
        **_envelope_fields(),
        "outcome_kind": outcome,
        "failure": runtime._failure(
            runtime.ProviderFailureClass.PROVIDER_FAILURE,
            "provider_execution_failed",
            retryable=False,
        ),
    }
    envelope = runtime.ProviderCanonicalResultEnvelope.create(
        **fields, provider_output=runtime._AcceptedManagedProviderOutput(payload=payload),
    )
    empty = runtime.ProviderCanonicalResultEnvelope.create(**fields, provider_output=None)
    assert envelope.provider_output is None
    assert "_accepted_managed_payload" not in envelope.__dict__
    assert canonical_json_bytes(envelope) == canonical_json_bytes(empty)


def test_runtime_work_product_uses_the_ingress_typed_proposal(tmp_path, monkeypatch, environment_factory):
    environment = environment_factory(tmp_path)
    accepted = []
    projected = []
    decode = runtime.accept_managed_provider_generation_text
    project = products._assistant_turn_from_progress

    def capture_decode(*args, **kwargs):
        value = decode(*args, **kwargs)
        accepted.append(value)
        return value

    def capture_projection(proposal):
        projected.append(proposal)
        return project(proposal)

    monkeypatch.setattr(runtime, "accept_managed_provider_generation_text", capture_decode)
    monkeypatch.setattr(products, "_assistant_turn_from_progress", capture_projection)
    assert _dispatch(environment).state == "completed"
    assert len(accepted) == 1
    assert projected and projected[0] is accepted[0].proposal
