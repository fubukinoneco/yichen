from dataclasses import replace

import pytest

from core.yichen_llm_workbench.v2 import artifacts, composition, main_agent, planning
from core.yichen_llm_workbench.v2.accepted_domain_payload import transfer_domain_payload
from core.yichen_llm_workbench.v2.budget import B06EventCodec
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.lifecycle import DomainEventRecord, DomainEventView
from core.yichen_llm_workbench.v2.steps import CursorKind, STEP_CURSOR_EVENT, StepCursorEventData, StepExecutionCursor
from tests.yichen_llm_workbench.v2.test_artifacts import _ingress, _initialize_execution, _registry
from tests.yichen_llm_workbench.v2.test_budget import _IncrementalBudgetReader, _stack
from tests.yichen_llm_workbench.v2.test_composition import _route
from tests.yichen_llm_workbench.v2.test_incremental_live_projections import MemoryStore
from tests.yichen_llm_workbench.v2.test_provider_runtime import _dispatch
from core.yichen_llm_workbench.v2.store import TaskExecutionStore


@pytest.mark.parametrize("domain", ["b05", "b06"])
def test_domain_fact_creation_calculates_each_digest_once_and_cold_input_checks_it(
    monkeypatch, domain,
):
    from core.yichen_llm_workbench.v2 import budget
    from core.yichen_llm_workbench.v2.contracts import WorkbenchV2Contract

    class Body(WorkbenchV2Contract):
        text: str

    module = planning if domain == "b05" else budget
    prefix = domain.upper()
    codec = getattr(module, f"{prefix}EventCodec")({f"{domain}.example": Body})
    basis = getattr(module, f"{prefix}EventBasis")(
        execution_id="task-1", previous_head_sequence=1,
        previous_head_transaction_sha256="a" * 64, generation=1,
        main_agent_owner_sha256="b" * 64, session_id="session-1",
        lease_id="lease-1", lease_owner_ref="worker-1",
    )
    original = module.canonical_sha256
    digests = []

    def digest(value):
        digests.append(value)
        return original(value)

    monkeypatch.setattr(module, "canonical_sha256", digest)
    fact = codec.make_fact(
        event_type=f"{domain}.example", body=Body(text="one result"),
        command_id="command-1", command_payload_sha256="c" * 64,
        basis=basis, previous_state=getattr(module, f"{prefix}FoldState")(
            execution_id="task-1",
        ),
    )
    assert len(digests) == 3  # Artifact references, body, and event, once each.
    envelope_type = getattr(module, f"{prefix}EventEnvelope")
    encoded = artifacts.canonical_json_bytes(fact.payload)
    cold = envelope_type.model_validate_json(encoded)
    assert cold.body["text"] == "one result"
    tampered = cold.model_dump(mode="json")
    tampered["body"]["text"] = "changed"
    with pytest.raises(ValueError, match="body digest"):
        envelope_type.model_validate(tampered)
    with pytest.raises(ValueError, match="event digest"):
        cold.model_copy(update={"command_id": "changed"})
    with pytest.raises(ValueError):
        codec.make_fact(
            event_type=f"{domain}.example", body=Body(text="one result"),
            command_id="", command_payload_sha256="c" * 64,
            basis=basis, previous_state=getattr(module, f"{prefix}FoldState")(
                execution_id="task-1",
            ),
        )


def _intent_record(codec, state, sequence, attempt, *, cursor_revision=None):
    cursor = StepExecutionCursor(
        step_id="step-1", cursor_revision=sequence if cursor_revision is None else cursor_revision, kind=CursorKind.TOOL_INTENT,
        attempt_id=attempt, request_sha256="a" * 64, frozen_step_sha256="b" * 64,
        outcome_known=False,
    )
    fact = codec.make_fact(
        event_type=STEP_CURSOR_EVENT, body=StepCursorEventData(cursor=cursor),
        command_id=f"command-{sequence}", command_payload_sha256="c" * 64,
        basis=planning.B05EventBasis(
            execution_id="task-1", previous_head_sequence=sequence - 1,
            previous_head_transaction_sha256="d" * 64, generation=1,
            main_agent_owner_sha256="e" * 64, session_id="session-1",
            lease_id="lease-1", lease_owner_ref="worker-1",
        ), previous_state=state,
    )
    record = DomainEventRecord.model_construct(
        transaction_sequence=sequence, transaction_sha256=f"{sequence:064x}",
        generation=1, event_index=0, event_id=f"event-{sequence}",
        event_type=fact.event_type, payload=fact.payload,
        payload_sha256=canonical_sha256(fact.payload), artifact_refs=(),
        occurred_at_unix_ms=sequence,
    )
    return transfer_domain_payload(fact, record)


def _stream(records):
    return DomainEventView(
        execution_id="task-1", head_sequence=records[-1].transaction_sequence,
        head_transaction_sha256=records[-1].transaction_sha256,
        generation=1, events=tuple(records),
    )


@pytest.mark.parametrize("history_size", [1, 10, 100])
def test_tool_intent_index_only_advances_new_records_and_retains_duplicates(monkeypatch, history_size):
    codec = planning.B05EventCodec({STEP_CURSOR_EVENT: StepCursorEventData})
    reader = MemoryStore()
    state = planning.B05FoldState(execution_id="task-1")
    records = []
    for number in range(2, history_size + 2):
        records.append(_intent_record(codec, state, number, f"attempt-{number}"))
        state = codec.fold_read_stream(reader, _stream(records))
    old_state = state
    selected = old_state.tool_intent_sources("step-1", "attempt-2")
    assert len(selected) == 1
    decoded = []
    original = codec.decode_record

    def decode(record, **kwargs):
        decoded.append(record.event_id)
        return original(record, **kwargs)

    monkeypatch.setattr(codec, "decode_record", decode)
    records.append(_intent_record(codec, state, history_size + 2, "attempt-2"))
    old_records = {id(item) for item in records[:-1]}
    original_getattribute = DomainEventRecord.__getattribute__

    def no_history_scan(record, name):
        if name == "event_type" and id(record) in old_records:
            pytest.fail("old domain prefix was scanned")
        return original_getattribute(record, name)

    monkeypatch.setattr(DomainEventRecord, "__getattribute__", no_history_scan)
    state = codec.fold_read_stream(reader, _stream(records))
    assert decoded == [f"event-{history_size + 2}"]
    assert len(state.tool_intent_sources("step-1", "attempt-2")) == 2
    assert old_state.tool_intent_sources("step-1", "attempt-2") is selected
    assert codec.fold_read_stream(reader, _stream(records)) is state
    assert state.tool_intent_sources("step-2", "attempt-2") == ()


def test_current_budget_fold_reuses_governor_projection_without_old_decode(tmp_path, monkeypatch):
    stack = _stack(tmp_path)
    reader = _IncrementalBudgetReader(stack.lifecycle)
    stack.governor._reader = reader
    stack.governor.read_state(stack.execution_id)
    monkeypatch.setattr(B06EventCodec, "decode_record", lambda *_: pytest.fail("old budget decoded"))
    folded = stack.governor._codec.read_fold(reader, stack.execution_id)
    assert folded.execution_id == stack.execution_id
    assert stack.governor._codec.read_fold(reader, stack.execution_id) is folded


def test_tool_cursor_revision_index_retains_every_fact_and_flags_regression():
    codec = planning.B05EventCodec({STEP_CURSOR_EVENT: StepCursorEventData})
    reader = MemoryStore()
    first = _intent_record(codec, planning.B05FoldState(execution_id="task-1"), 2, "attempt-1")
    state = codec.fold_read_stream(reader, _stream([first]))
    second = _intent_record(codec, state, 3, "attempt-1", cursor_revision=2)
    updated = codec.fold_read_stream(reader, _stream([first, second]))
    assert len(updated.tool_cursor_events) == 2
    assert updated.latest_tool_cursor_by_attempt["attempt-1"].record is second
    assert updated.tool_cursor_revision_conflicts == frozenset({"attempt-1"})
    assert state.tool_cursor_revision_conflicts == frozenset()
    assert state.latest_tool_cursor_by_attempt["attempt-1"].record is first


def test_route_reuses_accepted_contract_but_rejects_constructed_invalid_route(monkeypatch):
    route = _route("a" * 64)
    with monkeypatch.context() as patch:
        patch.setattr(composition, "canonical_json_bytes", lambda *_: pytest.fail("accepted route encoded"))
        assert composition.ManagementRouteRegistry._validate_route(route) is route
        materialized = route.materialize_for_task_settings(
            settings_revision=9, admission_task_settings_sha256="b" * 64,
            reasoning_option_ref="reasoning:high", configured_target_context_tokens=200_000,
        )
        assert materialized.capability is route.capability
    forged = type(route).model_construct(**{
        **{name: getattr(route, name) for name in type(route).model_fields},
        "settings_revision": -1,
    })
    with pytest.raises(composition.ProductionCompositionError):
        composition.ManagementRouteRegistry._validate_route(forged)


def test_projection_persistence_never_reads_just_written_projection(tmp_path, monkeypatch):
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    service = artifacts.ArtifactIngressService(artifact_store=store, projector_registry=_registry())
    descriptor = service.ingest(_ingress("visible result"), "visible result")
    reads = []
    encoded_surfaces = []
    original = store.read_artifact
    original_encode = artifacts.canonical_json_bytes

    def encode(value):
        if hasattr(value, "get") and value.get("surface") in {item.value for item in artifacts.ProjectionSurface}:
            encoded_surfaces.append(value["surface"])
        return original_encode(value)

    def read(execution_id, artifact):
        reads.append(artifact)
        assert artifact.media_type != artifacts.OUTPUT_PROJECTION_MEDIA_TYPE
        return original(execution_id, artifact)

    monkeypatch.setattr(store, "read_artifact", read)
    monkeypatch.setattr(artifacts, "canonical_json_bytes", encode)
    bundle = service.project(descriptor)
    assert reads == [descriptor.artifact]
    assert sorted(encoded_surfaces) == sorted(item.value for item in artifacts.ProjectionSurface)
    assert {bundle.model.surface, bundle.ledger.surface, bundle.ui_diagnostic.surface} == set(artifacts.ProjectionSurface)
    for projection in (bundle.model, bundle.ledger, bundle.ui_diagnostic):
        assert original("task-1", projection.artifact) == artifacts.canonical_json_bytes(projection.payload)


def test_registered_projection_retains_typed_content_and_cold_validation(monkeypatch):
    content = main_agent.ModelSafeContextProjection(budget={"remaining": 10})
    bindings = dict(
        source_authority_ref="source:test", projection_ref="projection:test",
        projection_schema_sha256="a" * 64, execution_id="task-1", generation=1,
        b04_head_sequence=1, b04_head_transaction_sha256="b" * 64,
        plan_revision_id="plan-1", plan_sha256="c" * 64, request_sha256="d" * 64,
    )
    with monkeypatch.context() as patch:
        patch.setattr(main_agent, "canonical_json_bytes", lambda *_: pytest.fail("internal projection encoded twice"))
        projection = main_agent.RegisteredPromptProjection.from_model_safe_content(content=content, **bindings)
    assert projection.accepted_model_safe_content(type(content)) is content
    cold = main_agent.RegisteredPromptProjection.model_validate_json(artifacts.canonical_json_bytes(projection))
    assert cold.content == projection.content
    changed = projection.model_copy(update={"generation": 2})
    assert changed.accepted_model_safe_content(type(content)) is None
    with pytest.raises(ValueError, match="digest"):
        projection.model_copy(update={"content_sha256": "f" * 64})


def test_provider_bundle_reuses_accepted_bytes_but_rechecks_terminal_binding(
    tmp_path, environment_factory, monkeypatch,
):
    from core.yichen_llm_workbench.v2 import provider_runtime as runtime

    environment = environment_factory(tmp_path)
    _dispatch(environment)
    identity = environment.executor._identity(environment.prepared, environment.attempt_id)
    state = environment.executor._attempts.read(identity)
    cache = MemoryStore()
    monkeypatch.setattr(environment.task_store, "_cached_live_value", cache._cached_live_value)
    bundle = runtime._read_verified_provider_bundle(
        task_store=environment.task_store, prepared=environment.prepared, state=state,
    )
    assert bundle is state.result_durable.projection_bundle
    monkeypatch.setattr(environment.task_store, "read_artifact", lambda *_: pytest.fail("accepted bundle read again"))
    monkeypatch.setattr(runtime.ProviderCanonicalResultEnvelope, "model_validate_json", lambda *_: pytest.fail("accepted bundle decoded again"))
    assert runtime._read_verified_provider_bundle(
        task_store=environment.task_store, prepared=environment.prepared, state=state,
    ) is bundle
    terminal = state.terminal
    changed = type(terminal).model_construct(**{
        **{name: getattr(terminal, name) for name in type(terminal).model_fields},
        "result_durable_fact_sha256": "f" * 64,
    })
    with pytest.raises(runtime.ProviderRuntimeCorruptionError, match="binding"):
        runtime._read_verified_provider_bundle(
            task_store=environment.task_store, prepared=environment.prepared,
            state=replace(state, terminal=changed),
        )


def test_b09_generated_event_passes_accepted_record_to_codec_consumers(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2.tools import tool_attempt_codec as codec
    from core.yichen_llm_workbench.v2.tools import result_projection
    from core.yichen_llm_workbench.v2.tools.execution_gateway import B03DurableToolAttemptLedger
    from core.yichen_llm_workbench.v2.tools.tool_attempt_records import ToolAttemptSnapshotFact
    from tests.yichen_llm_workbench.v2.test_unified_tools import (
        _Backend, _common_descriptor, _gateway_with_backend, _invocation,
        _outcome, _registry_context,
    )

    descriptor = _common_descriptor()
    _, envelope, disclosure = _registry_context(descriptor)
    attempt_ref = "accepted-b09"
    invocation, receipt, decision = _invocation(descriptor, envelope, disclosure, attempt_ref=attempt_ref)
    created_digests = []
    original_digest = result_projection.canonical_sha256

    def result_digest(value):
        if isinstance(value, dict):
            if "artifact_bundle" in value:
                created_digests.append("projected")
            elif "canonical_artifact_ref" in value:
                created_digests.append("binding")
            elif "attempt_state" in value and "payload" in value:
                created_digests.append("outcome")
        return original_digest(value)

    monkeypatch.setattr(result_projection, "canonical_sha256", result_digest)
    gateway = _gateway_with_backend(tmp_path, descriptor, _Backend(descriptor.descriptor_ref, _outcome(attempt_ref=attempt_ref)))
    gateway.execute(envelope=envelope, disclosure=disclosure, invocation=invocation, effect_receipt=receipt, authorization=decision)
    record = gateway.read_attempt(attempt_ref)
    assert sorted(created_digests) == ["binding", "outcome", "projected"]
    from core.yichen_llm_workbench.v2.contracts import ArtifactRef

    authority = ArtifactRef(
        artifact_ref="artifact:" + "a" * 64, sha256="a" * 64, size_bytes=1,
        media_type=codec.B09_TOOL_ATTEMPT_AUTHORITY_MEDIA_TYPE,
    )
    fact_digests = []
    original_fact_digest = codec.canonical_sha256

    def fact_digest(value):
        if isinstance(value, dict) and "authority_artifact" in value:
            fact_digests.append(value)
        return original_fact_digest(value)

    with monkeypatch.context() as patch:
        patch.setattr(codec, "canonical_sha256", fact_digest)
        compact_fact = codec._B09ReferencedToolAttemptSnapshotFact.create(
            execution_id=invocation.execution_id, attempt_ref=attempt_ref,
            expected_record_sha256="f" * 64, authority_artifact=authority, record=record,
        )
        assert len(fact_digests) == 1
    assert type(compact_fact).model_validate_json(
        artifacts.canonical_json_bytes(compact_fact),
    ) == compact_fact
    with pytest.raises(ValueError, match="digest"):
        compact_fact.model_copy(update={"attempt_ref": "changed"})
    fact = ToolAttemptSnapshotFact.create(
        execution_id=invocation.execution_id, attempt_ref=attempt_ref,
        expected_record_sha256="f" * 64, record=record,
    )
    ledger = object.__new__(B03DurableToolAttemptLedger)
    ledger._execution_id = invocation.execution_id
    event = ledger._event(fact, accepted_record=record)
    monkeypatch.setattr(codec, "canonical_json_bytes", lambda *_: pytest.fail("generated B09 fact encoded again"))
    assert codec._parse_b09_tool_attempt_fact(event.payload, source=event) is fact
    assert codec._hydrate_b09_tool_attempt_fact(
        fact, store=None, execution_id=invocation.execution_id, source=event,
    ) is record
    with pytest.raises(codec.ToolGatewayConflictError, match="another Task"):
        codec._hydrate_b09_tool_attempt_fact(fact, store=None, execution_id="foreign-task", source=event)


@pytest.mark.parametrize("kind", ["request", "outcome"])
def test_backend_factory_computes_digest_once_and_cold_updates_stay_strict(monkeypatch, kind):
    from core.yichen_llm_workbench.v2.tools import tool_attempt_records as records
    from tests.yichen_llm_workbench.v2.test_unified_tools import _outcome

    calls = []
    original = records.canonical_sha256

    def digest(value):
        calls.append(value)
        return original(value)

    monkeypatch.setattr(records, "canonical_sha256", digest)
    if kind == "request":
        accepted = records.ToolBackendRequest.create(
            execution_id="task-1", generation=1, step_id="step-1", attempt_ref="attempt-1",
            call_ref="call-1", descriptor_ref="tool:test", descriptor_sha256="a" * 64,
            arguments={"message": "hello"}, idempotency_key="attempt-1",
            effect_receipt_ref="receipt-1", effect_receipt_sha256="b" * 64,
            timeout_ms=1000, deadline_unix_ms=2000,
        )
        digest_field = "request_sha256"
        invalid_change = {"timeout_ms": -1}
    else:
        accepted = _outcome(attempt_ref="attempt-1")
        digest_field = "outcome_sha256"
        invalid_change = {"outcome_known": False}
    assert len(calls) == 1
    unsigned = accepted.model_dump(mode="json", exclude={digest_field})
    assert getattr(accepted, digest_field) == original(unsigned)
    assert type(accepted).model_validate_json(artifacts.canonical_json_bytes(accepted)) == accepted
    with pytest.raises(ValueError):
        accepted.model_copy(update=invalid_change)
    with pytest.raises(ValueError, match="digest"):
        accepted.model_copy(update={digest_field: "f" * 64})


def test_prepared_projection_bytes_are_bound_to_detached_immutable_payload():
    raw = {"surface": "ledger", "values": [1, 2]}
    prepared = artifacts._PreparedProjectionPayload(raw)
    raw["values"].append(3)
    assert prepared.encoded == b'{"surface":"ledger","values":[1,2]}'
    assert list(prepared.payload["values"]) == [1, 2]
    with pytest.raises(ValueError):
        artifacts._PreparedProjectionPayload({"value": float("nan")})


def test_accepted_managed_projection_and_static_schema_do_not_json_roundtrip(monkeypatch):
    from core.yichen_llm_workbench.v2 import managed_provider_wire as wire
    from tests.yichen_llm_workbench.v2.test_managed_provider_generation import _prompt

    prompt = _prompt()
    expected = wire.model_facing_task_state(prompt)
    with monkeypatch.context() as patch:
        patch.setattr(wire, "canonical_json_bytes", lambda *_: pytest.fail("accepted managed value encoded"))
        assert wire._model_facing_task_state_from_accepted_prompt(prompt) == expected
        schema = wire.managed_provider_response_schema()
        schema.clear()
        assert wire.managed_provider_response_schema()
        generation = wire._step_generation_schema(None)
        generation.clear()
        assert wire._step_generation_schema(None)
    for field in ("context", "business_input"):
        for value in (float("nan"), float("inf"), float("-inf")):
            with pytest.raises(ValueError, match="finite"):
                prompt.model_copy(update={field: {"value": value}})
            unaccepted = type(prompt).model_construct(**{
                **prompt.model_dump(mode="python"), field: {"value": value},
            })
            with pytest.raises(ValueError, match="finite"):
                wire.model_facing_task_state(unaccepted)
    valid = prompt.model_copy(update={"context": {"value": 0.5}})
    assert wire.model_facing_task_state(valid).context["value"] == 0.5
