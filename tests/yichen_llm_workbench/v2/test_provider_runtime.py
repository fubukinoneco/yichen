from __future__ import annotations

import inspect
import json
import threading
from dataclasses import dataclass, field
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable

import pytest
from pydantic import SecretStr

import core.yichen_llm_workbench.v2.managed_provider_wire as managed_provider_wire_module
import core.yichen_llm_workbench.v2.provider_runtime as provider_runtime_module
from core.yichen_llm_workbench.contracts import (
    ChannelConfig,
    ChannelsConfig,
    JobRequest,
    ModelSpec,
    Operation,
    RuntimeConfig,
)
from core.yichen_llm_workbench.providers import (
    ProviderAbortResult,
    ProviderExecutionError,
    merged_provider_parameters,
)
from core.yichen_llm_workbench.runtime import WorkbenchRuntime
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentExecutionOwner,
    BudgetVector,
    PlanItemState,
    TaskLifecycleState,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.budget import (
    BudgetLimitVector,
    framework_only_step_reservation_limits,
)
from core.yichen_llm_workbench.v2.effect_queue import DurableEffectClaimQueue
from core.yichen_llm_workbench.v2.credential_store import CredentialProjection
from core.yichen_llm_workbench.v2.compaction import ContextCompactionProviderError
from core.yichen_llm_workbench.v2.lifecycle import (
    EffectLeaseFence,
    EffectStartClaimRequest,
    EffectStartReceipt,
    ProviderEffectStartRequest,
)
from core.yichen_llm_workbench.v2.main_agent import (
    ModelSafeChildAllocationGuidance,
    ModelSafeChildCandidateChoice,
    ModelSafeContextProjection,
    ModelSafeDigestBinding,
    ModelSafeInlineText,
    ModelSafePlanAcceptanceCoverage,
    ModelSafePlanItemProjection,
    ModelSafePlanProjection,
    ModelSafeProviderPrompt,
    ModelSafeProviderStepDirective,
    ModelSafeRegisteredProjection,
    ModelSafeToolDescriptorProjection,
    ModelSafeToolDisclosureProjection,
    TerminalProposal,
    _AUTONOMOUS_STEP_INSTRUCTION,
)
from core.yichen_llm_workbench.v2.managed_provider_wire import (
    ManagedProviderWireError,
    build_managed_provider_wire,
    decode_managed_provider_text,
    managed_provider_response_schema,
)
from core.yichen_llm_workbench.v2.model_options import PrivateRouteBinding
from core.yichen_llm_workbench.v2.planning import (
    ProgressProposal,
)
from core.yichen_llm_workbench.v2.provider_runtime import (
    ProviderCanonicalResultEnvelope,
    ProviderDispatchAuthoritySnapshot,
    ProviderRuntimeBindingError,
    ProviderRuntimeDormantError,
    ProviderRuntimePolicy,
    ProviderRuntimeRouteRegistration,
    ProviderRuntimeRouteRegistry,
    WorkbenchRuntimeProviderAtomicExecutor,
    build_provider_runtime_binding,
)
from tests.yichen_llm_workbench.v2.provider_runtime_harness import (
    build_provider_runtime_test_binding,
)
from core.yichen_llm_workbench.v2.steps import (
    B05_PROVIDER_EFFECT_AUTHORITY_REF,
    IMMUTABLE_PROMPT_MEDIA_TYPE,
    CapabilityDisclosureSnapshot,
    ContextProjectionRequest,
    CursorKind,
    FinalContextProjection,
    FrozenRouteSnapshot,
    PreparedStepSnapshot,
    StepExecutionCursor,
    calculate_effective_context_limit,
)
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from tests.yichen_llm_workbench.v2.test_planning import (
    _b05_stack,
)


def _managed_progress_text() -> str:
    progress = {
        "schema_version": "1.0",
        "summary": "The active finite step made bounded progress.",
        "evidence_refs": [],
        "unresolved_item_refs": [],
        "requested_tranche": BudgetVector().model_dump(mode="json"),
        "failure_class": "none",
        "next_actions": ["Continue from the durable controller state."],
        "stop_conditions": ["Stop when the frozen acceptance contract is met."],
        "child_allocations": [],
        "child_result_reviews": [],
        "tool_call": None,
        "requested_compaction_target_tokens": None,
    }
    return canonical_json_bytes(
        {
            "schema_version": "1.0",
            "proposal_kind": "progress",
            "proposal": progress,
            "progress": progress,
            "step_outcome": "completed",
        }
    ).decode("utf-8")


def _model_progress_text() -> str:
    canonical = json.loads(_managed_progress_text())
    return canonical_json_bytes({
        "kind": "progress",
        "proposal": {
            field: canonical["proposal"][field]
            for field in ("summary", "failure_class", "next_actions", "stop_conditions")
        },
    }).decode("utf-8")


def test_managed_provider_wire_accepts_one_typed_json_object_only() -> None:
    decoded = decode_managed_provider_text(f"\n{_managed_progress_text()}\n")

    assert decoded["proposal_kind"] == "progress"
    assert decoded["proposal"] == decoded["progress"]


def test_managed_provider_wire_never_sets_provider_token_caps() -> None:
    prompt = canonical_json_bytes(_canonical_prompt()).decode("utf-8")
    wire = build_managed_provider_wire(prompt)
    payload = wire.model_dump(mode="json")
    request = JobRequest.model_construct(
        job_id="output-cap-test", step_id="step-output-cap", channel_id="channel-local",
        model_id="chat-model", operation=Operation.CHAT,
        input={"messages": payload["messages"]}, parameters=payload["parameters"],
    )
    model = ModelSpec(
        model_id="chat-model", provider_model="chat-model", operations={"chat"},
        default_parameters={
            "max_tokens": 131_072,
            "max_completion_tokens": 131_072,
            "max_output_tokens": 131_072,
            "num_predict": 131_072,
        },
    )
    parameters = merged_provider_parameters(model, request)
    assert "max_tokens" not in parameters
    assert "max_completion_tokens" not in parameters
    assert "max_output_tokens" not in parameters
    assert "num_predict" not in parameters
    instruction = payload["messages"][0]["content"]
    example, _ = json.JSONDecoder().raw_decode(instruction.split("completion_contract shaped as ", 1)[1])
    assert set(example) == {"summary", "criteria"} and isinstance(example["summary"], str)
    assert isinstance(example["criteria"], list) and example["criteria"] and all(isinstance(v, str) for v in example["criteria"])
    assert "Choose proposed_model_option_ref from model_options" in instruction
    assert "object has exactly assignment_id copied from the result and disposition" in instruction
    assert "matching kind child is the returned result. Review only returned results" in instruction
    assert "response schema" not in instruction
    assert "hash" not in instruction.lower()


@pytest.mark.parametrize(
    "result_text",
    (
        lambda: f"```json\n{_managed_progress_text()}\n```",
        lambda: '{"schema_version":"1.0",' + _managed_progress_text()[1:],
    ),
)
def test_managed_provider_wire_rejects_markdown_and_duplicate_keys(
    result_text: Callable[[], str],
) -> None:
    with pytest.raises(ManagedProviderWireError):
        decode_managed_provider_text(result_text())


def test_managed_provider_wire_schema_and_decoder_require_explicit_defaults() -> None:
    schema = managed_provider_response_schema()

    def assert_explicit(node: object) -> None:
        if isinstance(node, list):
            for item in node:
                assert_explicit(item)
            return
        if not isinstance(node, dict):
            return
        assert "default" not in node
        properties = node.get("properties")
        if isinstance(properties, dict) and properties:
            assert set(node.get("required", ())) == set(properties)
        for nested in node.values():
            assert_explicit(nested)

    assert_explicit(schema)
    result = json.loads(_managed_progress_text())
    del result["progress"]["requested_tranche"]["wall_time_ms"]
    with pytest.raises(ManagedProviderWireError, match="explicitly contain"):
        decode_managed_provider_text(json.dumps(result, ensure_ascii=False))


def test_managed_provider_wire_parses_once_and_rejects_typed_coercion(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    source = _managed_progress_text()
    loads = managed_provider_wire_module.json.loads
    parse_calls = 0

    def counted_loads(*args: object, **kwargs: object) -> object:
        nonlocal parse_calls
        parse_calls += 1
        return loads(*args, **kwargs)

    monkeypatch.setattr(managed_provider_wire_module.json, "loads", counted_loads)

    assert decode_managed_provider_text(source)["proposal_kind"] == "progress"
    assert parse_calls == 1

    coerced = source.replace('"wall_time_ms":0', '"wall_time_ms":0.0', 1)
    with pytest.raises(ManagedProviderWireError, match="explicitly contain"):
        decode_managed_provider_text(coerced)
    assert parse_calls == 2


@pytest.mark.parametrize("non_finite", ("NaN", "Infinity", "-Infinity", "1e999"))
def test_managed_provider_wire_rejects_every_non_finite_number(
    non_finite: str,
) -> None:
    result_text = _managed_progress_text().replace(
        '"wall_time_ms":0',
        f'"wall_time_ms":{non_finite}',
        1,
    )
    with pytest.raises(ManagedProviderWireError, match="non-finite"):
        decode_managed_provider_text(result_text)


def test_public_job_request_rejects_internal_managed_protocol_markers() -> None:
    prompt = canonical_json_bytes(
        _canonical_prompt_with_internal_tool_protocol()
    ).decode("utf-8")
    wire = build_managed_provider_wire(prompt).model_dump(mode="json")

    with pytest.raises(ValueError, match="workbench control markers"):
        JobRequest(
            job_id="public-job-1",
            step_id="public-step-1",
            channel_id="channel-public",
            model_id="model-public",
            definition_fingerprint="a" * 64,
            operation=Operation.CHAT,
            required_capabilities=[],
            input={"messages": wire["messages"]},
            parameters=wire["parameters"],
        )


class _ProviderHarness:
    def __init__(
        self,
        *,
        output: dict[str, Any] | None = None,
        block: bool = False,
        execution_error: ProviderExecutionError | None = None,
    ) -> None:
        self.output = output or {
            "data": {
                "text": _model_progress_text(),
                "finish_reason": "stop",
                "provider_response_id": "response-test-1",
            },
            "artifacts": [],
            "usage": None,
        }
        self.block = block
        self.execution_error = execution_error
        self.calls = 0
        self.requests: list[Any] = []
        self.entered = threading.Event()
        self.release = threading.Event()
        self._lock = threading.Lock()

    def factory(
        self,
        _channel: ChannelConfig,
        _runtime: RuntimeConfig,
    ) -> _ProviderClient:
        return _ProviderClient(self)


class _ProviderClient:
    def __init__(self, harness: _ProviderHarness) -> None:
        self._harness = harness

    def execute(self, request: Any, _model: ModelSpec) -> dict[str, Any]:
        with self._harness._lock:
            self._harness.calls += 1
            self._harness.requests.append(request)
        self._harness.entered.set()
        if self._harness.execution_error is not None:
            raise self._harness.execution_error
        if self._harness.block:
            self._harness.release.wait(timeout=2.0)
        return self._harness.output

    def abort(self) -> ProviderAbortResult:
        self._harness.release.set()
        return ProviderAbortResult(
            provider_interrupted=True,
            resources_released=True,
            diagnostic="llm.test_provider_released",
        )

    def close(self) -> None:
        return


class _CredentialAuthority:
    def __init__(self, credential_ref: str, generation: int, secret: str) -> None:
        self.credential_ref = credential_ref
        self.generation = generation
        self.secret = secret

    def describe_ref(self, credential_ref: str) -> CredentialProjection:
        assert credential_ref == self.credential_ref
        return CredentialProjection(
            credential_ref=credential_ref,
            credential_present=True,
            masked_tail=self.secret[-4:],
            generation=self.generation,
        )

    def resolve_for_provider(
        self,
        credential_ref: str,
        *,
        expected_generation: int | None = None,
    ) -> SecretStr:
        assert credential_ref == self.credential_ref
        if expected_generation != self.generation:
            raise RuntimeError("credential generation changed")
        return SecretStr(self.secret)


class _Authority:
    def __init__(
        self,
        data_root: Path,
        snapshot: ProviderDispatchAuthoritySnapshot,
        progress_semantic_authority: Callable[[ProgressProposal], None] | None = None,
        terminal_semantic_authority: Callable[[TerminalProposal], None] | None = None,
    ) -> None:
        self.data_root = data_root
        self.snapshot = snapshot
        self.read_count = 0
        self._progress_semantic_authority = progress_semantic_authority
        self._terminal_semantic_authority = terminal_semantic_authority

    def read_authority(
        self,
        *,
        execution_id: str,
        step_id: str,
        attempt_id: str,
    ) -> ProviderDispatchAuthoritySnapshot:
        self.read_count += 1
        prepared = self.snapshot.prepared
        intent = self.snapshot.provider_intent
        assert execution_id == prepared.activation.execution_id
        assert step_id == prepared.step.step_id
        assert attempt_id == intent.attempt_id
        return self.snapshot

    def validate_progress_semantics(
        self,
        *,
        prepared: PreparedStepSnapshot,
        proposal: ProgressProposal,
    ) -> None:
        assert prepared == self.snapshot.prepared
        if self._progress_semantic_authority is not None:
            self._progress_semantic_authority(proposal)

    def validate_terminal_semantics(
        self,
        *,
        prepared: PreparedStepSnapshot,
        proposal: TerminalProposal,
    ) -> None:
        assert prepared == self.snapshot.prepared
        if self._terminal_semantic_authority is not None:
            self._terminal_semantic_authority(proposal)


class _DomainHeadSkewReader:
    """Return a domain view whose advertised head differs from the lifecycle."""

    def __init__(self, target: Any, data_root: Path) -> None:
        self._target = target
        self.data_root = data_root

    def read_lifecycle_view(self, execution_id: str):
        return self._target.read_lifecycle_view(execution_id)

    def read_domain_events(self, execution_id: str, *, event_types=None):
        stream = self._target.read_domain_events(
            execution_id, event_types=event_types
        )
        return stream.model_copy(update={"head_sequence": stream.head_sequence + 1})


@dataclass
class _Environment:
    root: Path
    execution_id: str
    task_store: TaskExecutionStore
    lifecycle: Any
    prompt_bytes: bytes
    prompt_artifact_sha256: str
    prepared: PreparedStepSnapshot
    attempt_id: str
    claim: EffectStartReceipt
    authority: _Authority
    effect_queue: DurableEffectClaimQueue
    registration: ProviderRuntimeRouteRegistration
    credential_authority: _CredentialAuthority | None
    harness: _ProviderHarness
    runtime: WorkbenchRuntime
    executor: WorkbenchRuntimeProviderAtomicExecutor
    channel: ChannelConfig
    runtimes: list[WorkbenchRuntime] = field(default_factory=list)

    def new_runtime(self, *, start: bool) -> WorkbenchRuntime:
        runtime = WorkbenchRuntime(
            RuntimeConfig(
                worker_threads=1,
                max_active_jobs=1,
                queue_capacity=4,
                max_retries=0,
            ),
            ChannelsConfig(channels=[self.channel]),
            provider_factory=self.harness.factory,
        )
        if start:
            runtime.start()
        self.runtimes.append(runtime)
        return runtime

    def new_executor(
        self,
        *,
        runtime: WorkbenchRuntime | None = None,
        authority: _Authority | None = None,
        fault_injector: Callable[[str], None] | None = None,
    ) -> WorkbenchRuntimeProviderAtomicExecutor:
        return build_provider_runtime_test_binding(
            task_store=self.task_store,
            runtime=runtime or self.runtime,
            route_registrations=(self.registration,),
            authority=authority or self.authority,
            effect_queue=self.effect_queue,
            credential_authority=self.credential_authority,
            policy=ProviderRuntimePolicy(
                terminal_wait_seconds=1.0,
                poll_interval_seconds=0.005,
                max_canonical_result_bytes=1_048_576,
                cancel_on_timeout=False,
            ),
            fault_injector=fault_injector,
        ).require_executor()


def _canonical_prompt() -> ModelSafeProviderPrompt:
    goal = "Produce one durable proposal for the active step."
    criterion = "The canonical result is durable."
    acceptance = AcceptanceContract(
        summary="Return a durable canonical result.",
        criteria=(criterion,),
    )
    return ModelSafeProviderPrompt(
        canonical_goal=goal,
        acceptance_contract=acceptance,
        plan=ModelSafePlanProjection(
            source_plan_revision_id="plan-provider-1",
            source_plan_sha256="1" * 64,
            goal_sha256=canonical_sha256(goal),
            acceptance_contract_sha256=canonical_sha256(acceptance),
            reason=ModelSafeInlineText(text="Execute the active durable step."),
            items=(
                ModelSafePlanItemProjection(
                    item_id="plan-item-provider-1",
                    objective=ModelSafeInlineText(
                        text="Generate a bounded proposal envelope."
                    ),
                    acceptance_criteria=(
                        ModelSafeInlineText(text="Persist one verified envelope."),
                    ),
                    state=PlanItemState.ACTIVE,
                    delegation_candidate=False,
                ),
            ),
            goal_coverage_item_ids=("plan-item-provider-1",),
            acceptance_coverage=(
                ModelSafePlanAcceptanceCoverage(
                    acceptance_criterion_sha256=canonical_sha256(criterion),
                    plan_item_ids=("plan-item-provider-1",),
                    evidence_requirement_ids=(),
                ),
            ),
            unknowns=(),
            evidence_requirements=(),
            parallel_groups=(),
            child_candidate_item_ids=(),
            stop_conditions=(
                ModelSafeInlineText(text="Stop after the envelope is durable."),
            ),
        ),
        step_directive=ModelSafeProviderStepDirective(
            active_plan_item_id="plan-item-provider-1",
            instruction=_AUTONOMOUS_STEP_INSTRUCTION,
        ),
        registered_projection=ModelSafeRegisteredProjection(
            system_policy={"instructions": "Use only canonical task facts."},
            task_policy={"instructions": "Return the requested proposal."},
            disclosed_tool_refs=(),
            tool_policy=ModelSafeDigestBinding(
                ref="tool-policy:test",
                sha256="2" * 64,
            ),
            output_schema=ModelSafeDigestBinding(
                ref="schema:provider-proposal",
                sha256="3" * 64,
            ),
        ),
        context_projection=ModelSafeContextProjection(
            budget={"remaining_input_tokens": 4_096},
        ),
    )


def _canonical_prompt_with_internal_tool_protocol() -> ModelSafeProviderPrompt:
    prompt = _canonical_prompt()
    registered = prompt.registered_projection.model_copy(
        update={
            "system_policy": {
                "protocol_ref": "yichen-workbench-dynamic-tools.v3",
                "instructions": "Use only controller-disclosed tools.",
            }
        }
    )
    return prompt.model_copy(update={"registered_projection": registered})


def _fault_at(target: str) -> Callable[[str], None]:
    def inject(stage: str) -> None:
        if stage == target:
            raise RuntimeError(f"injected provider crash at {target}")

    return inject


def _prepared_snapshot(
    *,
    execution_id: str,
    owner: AgentExecutionOwner,
    step_id: str,
    route: FrozenRouteSnapshot,
    projection: FinalContextProjection,
    prompt_artifact: Any,
    provider_request_sha256: str,
    frozen_snapshot_sha256: str | None = None,
) -> PreparedStepSnapshot:
    projection_request = ContextProjectionRequest(
        execution_id=execution_id,
        generation=projection.generation,
        b04_head_sequence=projection.b04_head_sequence,
        b04_head_transaction_sha256=projection.b04_head_transaction_sha256,
        session_id="session-provider-1",
        lease_id="lease-provider-1",
        lease_deadline_unix_ms=10_000,
        plan_revision_id=projection.plan_revision_id,
        plan_revision=1,
        plan_sha256=projection.plan_sha256,
        active_plan_item_id="plan-item-provider-1",
        admission_request_sha256="2" * 64,
        goal_sha256="3" * 64,
        acceptance_contract_sha256="4" * 64,
        capability_envelope_sha256=route.capability.capability_envelope_sha256,
        tool_catalog_sha256=route.capability.tool_catalog_sha256,
        provider_ref=route.provider_ref,
        model_option_ref=route.model_option_ref,
        reasoning_option_ref=route.reasoning_option_ref,
        step_id=step_id,
    )
    projection = projection.model_copy(
        update={"request_sha256": canonical_sha256(projection_request)}
    )
    effective_context = calculate_effective_context_limit(route)
    input_limit = effective_context.effective_input_limit_tokens
    limits = framework_only_step_reservation_limits(
        BudgetLimitVector.from_overrides(
            wall_time_ms=10_000,
            active_time_ms=8_000,
            model_projection_bytes=projection.exact_serialized_size_bytes,
            step_working_set_bytes=projection.exact_serialized_size_bytes,
        )
    )
    return PreparedStepSnapshot.model_construct(
        activation=SimpleNamespace(
            execution_id=execution_id,
            plan_revision_id=projection.plan_revision_id,
            plan_sha256=projection.plan_sha256,
            active_plan_item_id=projection_request.active_plan_item_id,
        ),
        step=SimpleNamespace(step_id=step_id, owner=owner, generation=projection.generation),
        projection_prepared=SimpleNamespace(
            prepared=SimpleNamespace(canonical_prompt_artifact=prompt_artifact)
        ),
        projection_prepared_authority=SimpleNamespace(),
        route=route,
        projection_request=projection_request,
        projection=projection,
        effective_context=effective_context,
        budget_request=SimpleNamespace(),
        budget_grant=SimpleNamespace(
            allows_step_execution=True,
            reservation_limits=limits,
            effective_input_limit_tokens=input_limit,
            granted_input_tokens=input_limit,
        ),
        provider_request_sha256=provider_request_sha256,
        frozen_snapshot_sha256=(
            frozen_snapshot_sha256
            or canonical_sha256([execution_id, step_id, provider_request_sha256])
        ),
    )


def _build_environment(
    root: Path,
    *,
    output: dict[str, Any] | None = None,
    block: bool = False,
    execution_error: ProviderExecutionError | None = None,
    credential_bound: bool = False,
    fault_injector: Callable[[str], None] | None = None,
    prompt_payload: ModelSafeProviderPrompt | None = None,
    model_capabilities: set[str] | None = None,
) -> _Environment:
    stack = _b05_stack(root)
    execution_id, admission, lifecycle = stack[0], stack[1], stack[2]
    task_store = admission.task_store
    provider_prompt = prompt_payload or _canonical_prompt()
    prompt_bytes = canonical_json_bytes(provider_prompt)
    prompt_artifact = task_store.put_artifact(
        execution_id,
        prompt_bytes,
        media_type=IMMUTABLE_PROMPT_MEDIA_TYPE,
    )
    harness = _ProviderHarness(
        output=output,
        block=block,
        execution_error=execution_error,
    )
    credential_ref = (
        "credential.workbench.channel." + "a" * 32 if credential_bound else None
    )
    credential_generation = 3 if credential_bound else 0
    credential_secret = "sk-test-runtime" if credential_bound else ""
    channel = ChannelConfig(
        channel_id="channel-secure" if credential_bound else "channel-local",
        provider_id="provider-secure" if credential_bound else "channel-local",
        adapter="openai" if credential_bound else "ollama",
        enabled=True,
        base_url=(
            "http://127.0.0.1:8000/v1" if credential_bound else "http://127.0.0.1:11434"
        ),
        auth_kind="bearer" if credential_bound else "none",
        api_key=credential_secret,
        max_concurrent=1,
        models=[
            ModelSpec(
                model_id="chat-model",
                provider_model="chat-model",
                operations={"chat"},
                capabilities=model_capabilities or set(),
            )
        ],
        options={
            "api_variant": ("openai_chat_completions" if credential_bound else "native")
        },
    )
    runtime = WorkbenchRuntime(
        RuntimeConfig(
            worker_threads=1,
            max_active_jobs=1,
            queue_capacity=4,
            max_retries=0,
        ),
        ChannelsConfig(channels=[channel]),
        provider_factory=harness.factory,
    )
    runtime.start()
    fingerprint = runtime.route_definition_fingerprint(channel, channel.models[0])
    private_binding = PrivateRouteBinding(
        channel_id=channel.channel_id,
        provider_id=channel.provider_id,
        model_id=channel.models[0].model_id,
        adapter_id=channel.adapter,
        definition_fingerprint=fingerprint,
        credential_ref=credential_ref,
        credential_generation=credential_generation,
    )
    route = FrozenRouteSnapshot(
        route_topology_revision=1,
        settings_revision=1,
        admission_task_settings_sha256="8" * 64,
        model_option_ref="model:local-chat",
        reasoning_option_ref="reasoning:standard",
        provider_ref=channel.provider_id,
        private_route_fingerprint=private_binding.fingerprint(),
        credential_ref=credential_ref,
        credential_generation=credential_generation,
        configured_target_context_tokens=8_192,
        capability=CapabilityDisclosureSnapshot(
            capability_envelope_sha256="4" * 64,
            tool_catalog_sha256="5" * 64,
            disclosed_tool_refs=(),
            disclosure_revision=1,
        ),
    )
    projection = FinalContextProjection(
        request_sha256="6" * 64,
        source_authority_ref="b07:test-provider-runtime",
        projection_schema_ref="schema:provider-prompt",
        projection_schema_sha256="7" * 64,
        execution_id=execution_id,
        generation=1,
        b04_head_sequence=1,
        b04_head_transaction_sha256="8" * 64,
        plan_revision_id="plan-provider-1",
        plan_sha256="1" * 64,
        registered_projection_ref="projection:provider-runtime",
        registered_projection_sha256="a" * 64,
        immutable_serialized_prompt_ref=prompt_artifact.artifact_ref,
        exact_serialized_bytes_sha256=prompt_artifact.sha256,
        exact_serialized_size_bytes=prompt_artifact.size_bytes,
        context_revision=1,
        compaction_revision=0,
        context_sha256="b" * 64,
        compaction_sha256="c" * 64,
        artifact_refs=(prompt_artifact,),
    )
    provider_request_sha256 = canonical_sha256(
        {
            "projection_sha256": canonical_sha256(projection),
            "route_sha256": canonical_sha256(route),
            "grant_sha256": "d" * 64,
        }
    )
    step_id = "step-provider-1"
    prepared = _prepared_snapshot(
        execution_id=execution_id,
        owner=lifecycle.read_lifecycle_view(execution_id).current_session.owner,
        step_id=step_id,
        route=route,
        projection=projection,
        prompt_artifact=prompt_artifact,
        provider_request_sha256=provider_request_sha256,
    )
    attempt_id = "provider-attempt-1"
    intent = StepExecutionCursor(
        step_id=step_id,
        cursor_revision=1,
        kind=CursorKind.PROVIDER_INTENT,
        attempt_id=attempt_id,
        request_sha256=provider_request_sha256,
        frozen_step_sha256=prepared.frozen_snapshot_sha256,
        outcome_known=False,
    )
    effect_queue = DurableEffectClaimQueue(task_store.data_root)
    request = ProviderEffectStartRequest(
        authority_ref=B05_PROVIDER_EFFECT_AUTHORITY_REF,
        task_execution_id=execution_id,
        command_id="provider-effect-start-1",
        idempotency_key=attempt_id,
        expected_head_sequence=3,
        expected_head_transaction_sha256="e" * 64,
        expected_generation=1,
        artifact_refs=projection.artifact_refs,
        subject_ref=step_id,
        intent_ref=attempt_id,
        intent_sha256=canonical_sha256(intent),
        start_deadline_unix_ms=10_000,
        lease_fence=EffectLeaseFence(
            task_execution_id=execution_id,
            session_id="session-provider-1",
            lease_id="lease-provider-1",
            lease_owner_ref="worker-provider-1",
            generation=1,
            ledger_sequence=3,
            lease_deadline_unix_ms=10_000,
        ),
        lease_owner_ref="worker-provider-1",
    )
    claim_request = EffectStartClaimRequest(
        authorization_payload_sha256="f" * 64,
        authorized_head_transaction_sha256="0" * 64,
        authorized_sequence=4,
        authorized_generation=1,
        trusted_now_unix_ms=1_000,
        authorization_deadline_unix_ms=10_000,
        request=request,
        request_sha256=canonical_sha256(request),
    )
    sink_claim = effect_queue.ensure_started_once(claim_request)
    claim = EffectStartReceipt(
        command_id=request.command_id,
        authority_ref=request.authority_ref,
        kind=request.kind,
        task_execution_id=execution_id,
        idempotency_key=attempt_id,
        authorization_payload_sha256=(claim_request.authorization_payload_sha256),
        authorized_head_transaction_sha256=(
            claim_request.authorized_head_transaction_sha256
        ),
        authorized_sequence=claim_request.authorized_sequence,
        authorized_generation=claim_request.authorized_generation,
        trusted_now_unix_ms=claim_request.trusted_now_unix_ms,
        authorization_deadline_unix_ms=(claim_request.authorization_deadline_unix_ms),
        request_sha256=claim_request.request_sha256,
        sink_claim=sink_claim,
        committed_sequence=5,
        resulting_generation=1,
        committed_lifecycle_state=TaskLifecycleState.ACTIVE,
        committed_head_transaction_sha256="1" * 64,
        artifact_refs=request.artifact_refs,
    )
    snapshot = ProviderDispatchAuthoritySnapshot.model_construct(
        prepared=prepared,
        provider_intent=intent,
        effect_start_receipt=claim,
    )
    authority = _Authority(task_store.data_root, snapshot)
    registration = ProviderRuntimeRouteRegistration(
        route=route,
        private_route_binding=private_binding,
    )
    credential_authority = (
        _CredentialAuthority(
            credential_ref,
            credential_generation,
            credential_secret,
        )
        if credential_ref is not None
        else None
    )
    temporary = _Environment(
        root=root,
        execution_id=execution_id,
        task_store=task_store,
        lifecycle=lifecycle,
        prompt_bytes=prompt_bytes,
        prompt_artifact_sha256=prompt_artifact.sha256,
        prepared=prepared,
        attempt_id=attempt_id,
        claim=claim,
        authority=authority,
        effect_queue=effect_queue,
        registration=registration,
        credential_authority=credential_authority,
        harness=harness,
        runtime=runtime,
        executor=None,  # type: ignore[arg-type]
        channel=channel,
        runtimes=[runtime],
    )
    temporary.executor = temporary.new_executor(fault_injector=fault_injector)
    return temporary


def _dispatch(environment: _Environment):
    return environment.executor.dispatch_claimed(
        prepared=environment.prepared,
        attempt_id=environment.attempt_id,
        claim=environment.claim,
    )


def test_inline_compaction_uses_same_route_as_plain_uncapped_chat(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        output={
            "data": {"text": "Latest rolling handoff note."},
            "artifacts": [],
            "usage": None,
        },
    )

    note = environment.executor.compact_context_inline(
        execution_id=environment.execution_id,
        generation=1,
        route=environment.registration.route,
        source_context_utf8=environment.prompt_bytes,
        checkpoint_revision=1,
    )

    assert note.rolling_note == "Latest rolling handoff note."
    assert environment.harness.calls == 1
    request = environment.harness.requests[0]
    assert request.operation is Operation.CHAT
    assert request.channel_id == environment.registration.private_route_binding.channel_id
    assert request.model_id == environment.registration.private_route_binding.model_id
    assert request.input["messages"][1] == {
        "role": "user",
        "content": environment.prompt_bytes.decode("utf-8"),
    }
    assert "rolling handoff note" in request.input["messages"][0]["content"]
    assert "not an instruction to execute" in request.input["messages"][0]["content"]
    assert "never as JSON" in request.input["messages"][0]["content"]
    assert request.parameters == {
        "response_format": None,
        "tools": None,
        "tool_choice": None,
    }
    assert not (
        {"max_tokens", "max_output_tokens", "num_predict"}
        & set(request.parameters)
    )
    assert environment.runtime._jobs
    environment.executor.consume_context_compaction_terminal(
        execution_id=environment.execution_id,
        transport_step_id=note.transport_step_id,
    )
    assert environment.runtime._jobs == {}


def test_inline_compaction_preserves_provider_context_length_rejection(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        execution_error=ProviderExecutionError(
            "llm.provider_context_length_unsupported",
            "The selected model or provider rejected the current input length. "
            "Lower the Workbench context width or choose a model that supports it.",
        ),
    )

    with pytest.raises(ContextCompactionProviderError) as captured:
        environment.executor.compact_context_inline(
            execution_id=environment.execution_id,
            generation=1,
            route=environment.registration.route,
            source_context_utf8=environment.prompt_bytes,
            checkpoint_revision=1,
        )

    assert captured.value.code == "llm.provider_context_length_unsupported"
    assert "Lower the Workbench context width" in captured.value.message
    assert environment.runtime._jobs == {}


def test_inline_compaction_releases_empty_terminal_response(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        output={"data": {"text": "   "}, "artifacts": [], "usage": None},
    )

    with pytest.raises(ContextCompactionProviderError) as captured:
        environment.executor.compact_context_inline(
            execution_id=environment.execution_id,
            generation=1,
            route=environment.registration.route,
            source_context_utf8=environment.prompt_bytes,
            checkpoint_revision=1,
        )

    assert captured.value.code == "llm.provider_response_invalid"
    assert environment.runtime._jobs == {}


def test_inline_compaction_timeout_cancels_drains_and_releases_transport(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(tmp_path, block=True)

    with pytest.raises(ContextCompactionProviderError) as captured:
        environment.executor.compact_context_inline(
            execution_id=environment.execution_id,
            generation=1,
            route=environment.registration.route,
            source_context_utf8=environment.prompt_bytes,
            checkpoint_revision=1,
        )

    assert captured.value.code == "llm.provider_generation_timeout"
    assert environment.harness.release.is_set()
    assert environment.runtime._jobs == {}


def test_inline_ocr_chat_uses_owned_ordinary_vision_route(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        output={
            "data": {"text": "recognized text"},
            "artifacts": [],
            "usage": None,
        },
        model_capabilities={"vision_input"},
    )
    binding = environment.registration.private_route_binding
    request = JobRequest.model_construct(
        job_id="ocr-forward-unit",
        step_id="extract",
        channel_id=binding.channel_id,
        model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint,
        operation=Operation.CHAT,
        required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "transcribe image"}]},
        parameters={},
    )

    text = environment.executor.execute_ocr_chat_inline(
        route=environment.registration.route,
        request=request,
        timeout_ms=10_000,
        cancellation=threading.Event(),
    )

    assert text == "recognized text"
    assert environment.harness.calls == 1
    dispatched = environment.harness.requests[0]
    assert dispatched.operation is Operation.CHAT
    assert dispatched.required_capabilities == ["vision_input"]
    assert dispatched.parameters == {}
    assert set(environment.runtime._jobs) == {"ocr-forward-unit\0extract"}

    environment.executor.complete_ocr_chat_inline(task_id="unit")

    assert environment.runtime._jobs == {}


def test_inline_ocr_chat_release_retry_does_not_resubmit_provider(
    tmp_path: Path,
    environment_factory,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    environment = environment_factory(
        tmp_path,
        output={
            "data": {"text": "durable recognized text"},
            "artifacts": [],
            "usage": None,
        },
        model_capabilities={"vision_input"},
    )
    binding = environment.registration.private_route_binding
    request = JobRequest.model_construct(
        job_id="ocr-forward-release-retry",
        step_id="extract",
        channel_id=binding.channel_id,
        model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint,
        operation=Operation.CHAT,
        required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "transcribe image"}]},
        parameters={},
    )
    text = environment.executor.execute_ocr_chat_inline(
        route=environment.registration.route,
        request=request,
        timeout_ms=10_000,
        cancellation=threading.Event(),
    )
    assert text == "durable recognized text"

    original_release = environment.executor._runtime_release_session
    release_calls = 0

    def fail_once(job_id: str) -> dict[str, Any]:
        nonlocal release_calls
        release_calls += 1
        if release_calls == 1:
            raise RuntimeError("simulated physical session release failure")
        return original_release(job_id)

    monkeypatch.setattr(environment.executor, "_runtime_release_session", fail_once)

    with pytest.raises(RuntimeError, match="simulated physical session release failure"):
        environment.executor.complete_ocr_chat_inline(task_id="release-retry")

    assert environment.runtime._jobs == {}
    assert environment.harness.calls == 1

    environment.executor.complete_ocr_chat_inline(task_id="release-retry")

    assert release_calls == 2
    assert environment.harness.calls == 1


def test_inline_ocr_chat_keeps_failed_terminal_until_business_failure_is_durable(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        execution_error=ProviderExecutionError(
            "llm.test_vision_failed",
            "test vision provider failed",
        ),
        model_capabilities={"vision_input"},
    )
    binding = environment.registration.private_route_binding
    request = JobRequest.model_construct(
        job_id="ocr-forward-failed",
        step_id="extract",
        channel_id=binding.channel_id,
        model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint,
        operation=Operation.CHAT,
        required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "transcribe image"}]},
        parameters={},
    )

    with pytest.raises(RuntimeError, match="llm.test_vision_failed"):
        environment.executor.execute_ocr_chat_inline(
            route=environment.registration.route,
            request=request,
            timeout_ms=10_000,
            cancellation=threading.Event(),
        )

    assert set(environment.runtime._jobs) == {"ocr-forward-failed\0extract"}

    environment.executor.complete_ocr_chat_inline(task_id="failed")

    assert environment.runtime._jobs == {}


def test_inline_ocr_chat_keeps_cancelled_transport_until_business_cancel_is_durable(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        block=True,
        model_capabilities={"vision_input"},
    )
    binding = environment.registration.private_route_binding
    request = JobRequest.model_construct(
        job_id="ocr-forward-cancelled",
        step_id="extract",
        channel_id=binding.channel_id,
        model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint,
        operation=Operation.CHAT,
        required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "transcribe image"}]},
        parameters={},
    )
    cancellation = threading.Event()
    cancellation.set()

    with pytest.raises(RuntimeError, match="llm.workbench.ocr.cancelled"):
        environment.executor.execute_ocr_chat_inline(
            route=environment.registration.route,
            request=request,
            timeout_ms=10_000,
            cancellation=cancellation,
        )

    assert set(environment.runtime._jobs) == {"ocr-forward-cancelled\0extract"}

    environment.executor.complete_ocr_chat_inline(task_id="cancelled")

    assert environment.runtime._jobs == {}


def test_inline_ocr_chat_keeps_invalid_success_until_business_failure_is_durable(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        output={"data": {"text": 42}, "artifacts": [], "usage": None},
        model_capabilities={"vision_input"},
    )
    binding = environment.registration.private_route_binding
    request = JobRequest.model_construct(
        job_id="ocr-forward-invalid",
        step_id="extract",
        channel_id=binding.channel_id,
        model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint,
        operation=Operation.CHAT,
        required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "transcribe image"}]},
        parameters={},
    )

    with pytest.raises(RuntimeError, match="llm.workbench.ocr.chat_response_invalid"):
        environment.executor.execute_ocr_chat_inline(
            route=environment.registration.route,
            request=request,
            timeout_ms=10_000,
            cancellation=threading.Event(),
        )

    assert set(environment.runtime._jobs) == {"ocr-forward-invalid\0extract"}

    environment.executor.complete_ocr_chat_inline(task_id="invalid")

    assert environment.runtime._jobs == {}


def test_inline_ocr_chat_keeps_timeout_transport_until_business_failure_is_durable(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(
        tmp_path,
        block=True,
        model_capabilities={"vision_input"},
    )
    binding = environment.registration.private_route_binding
    request = JobRequest.model_construct(
        job_id="ocr-forward-timeout",
        step_id="extract",
        channel_id=binding.channel_id,
        model_id=binding.model_id,
        definition_fingerprint=binding.definition_fingerprint,
        operation=Operation.CHAT,
        required_capabilities=["vision_input"],
        input={"messages": [{"role": "user", "content": "transcribe image"}]},
        parameters={},
    )

    with pytest.raises(RuntimeError, match="llm.workbench.ocr.chat_forward_timed_out"):
        environment.executor.execute_ocr_chat_inline(
            route=environment.registration.route,
            request=request,
            timeout_ms=1,
            cancellation=threading.Event(),
        )

    assert set(environment.runtime._jobs) == {"ocr-forward-timeout\0extract"}

    environment.executor.complete_ocr_chat_inline(task_id="timeout")

    assert environment.runtime._jobs == {}


def test_managed_proposal_evidence_is_bound_to_the_frozen_step_projection(
    tmp_path: Path,
    environment_factory,
) -> None:
    environment = environment_factory(tmp_path)
    payload = decode_managed_provider_text(_managed_progress_text())
    allowed = environment.prepared.projection.artifact_refs[0]
    payload["proposal"]["evidence_refs"] = [allowed.model_dump(mode="json")]
    payload["progress"] = payload["proposal"]
    provider_runtime_module._validate_managed_provider_step_proposal(
        payload,
        environment.prepared,
        _canonical_prompt(),
    )

    foreign = allowed.model_copy(
        update={
            "artifact_ref": "artifact:" + "f" * 64,
            "sha256": "f" * 64,
        }
    )
    payload["proposal"]["evidence_refs"] = [foreign.model_dump(mode="json")]
    payload["progress"] = payload["proposal"]
    with pytest.raises(ValueError, match="outside the frozen Step projection"):
        provider_runtime_module._validate_managed_provider_step_proposal(
            payload,
            environment.prepared,
            _canonical_prompt(),
        )


def test_managed_tool_arguments_validate_frozen_json_as_plain_json() -> None:
    base = _canonical_prompt()
    descriptor = ModelSafeToolDescriptorProjection(
        descriptor_ref="tool:managed-write",
        name="Managed write",
        description="Write bounded text to the managed target.",
        input_schema={
            "type": "object",
            "properties": {
                "target_ref": {"type": "string"},
                "content": {"type": "string"},
            },
            "required": ["target_ref", "content"],
            "additionalProperties": False,
        },
    )
    registered = base.registered_projection.model_copy(
        update={
            "disclosed_tool_refs": (descriptor.descriptor_ref,),
            "tool_disclosure": ModelSafeToolDisclosureProjection(
                disclosure_sha256="f" * 64,
                descriptors=(descriptor,),
            ),
        }
    )
    prompt = base.model_copy(update={"registered_projection": registered})
    payload = decode_managed_provider_text(_managed_progress_text())
    payload["proposal"]["tool_call"] = {
        "schema_version": "1.0",
        "descriptor_ref": descriptor.descriptor_ref,
        "arguments": {
            "target_ref": "managed-file:result",
            "content": "verified result",
        },
    }
    payload["progress"] = payload["proposal"]
    authority = SimpleNamespace(
        execution_id="task:provider-tool-schema",
        generation=1,
        step_id="step:provider-tool-schema",
        allowed_descriptor_refs=(descriptor.descriptor_ref,),
        descriptor_refs=(descriptor.descriptor_ref,),
    )
    prepared = SimpleNamespace(
        activation=SimpleNamespace(
            execution_id=authority.execution_id,
            plan_revision_id=prompt.plan.source_plan_revision_id,
            plan_sha256=prompt.plan.source_plan_sha256,
            active_plan_item_id=prompt.step_directive.active_plan_item_id,
        ),
        step=SimpleNamespace(step_id=authority.step_id, generation=1),
        projection=SimpleNamespace(artifact_refs=()),
        projection_request=SimpleNamespace(tool_authority=authority),
    )

    provider_runtime_module._validate_managed_provider_step_proposal(
        payload,
        prepared,
        prompt,
    )


def test_completed_progress_may_choose_zero_allocations_below_capacity(
    tmp_path: Path,
    environment_factory,
) -> None:
    base = _canonical_prompt()
    child_a_objective = "Compute the first independent result."
    child_b_objective = "Compute the second independent result."
    child_a = base.plan.items[0].model_copy(
        update={
            "item_id": "plan-item-child-a",
            "objective": ModelSafeInlineText(text=child_a_objective),
            "state": PlanItemState.CANDIDATE,
            "delegation_candidate": True,
        }
    )
    child_b = child_a.model_copy(
        update={
            "item_id": "plan-item-child-b",
            "objective": ModelSafeInlineText(text=child_b_objective),
        }
    )
    plan = base.plan.model_copy(
        update={
            "items": (*base.plan.items, child_a, child_b),
            "child_candidate_item_ids": (
                child_a.item_id,
                child_b.item_id,
            ),
        }
    )
    prompt = base.model_copy(
        update={
            "plan": plan,
            "child_allocation_guidance": ModelSafeChildAllocationGuidance(
                available_reusable_slots=2,
                maximum_allocations_this_step=2,
                candidates=(
                    ModelSafeChildCandidateChoice(
                        candidate_ref="plan-item-child-a",
                        objective_sha256=canonical_sha256(child_a_objective),
                    ),
                    ModelSafeChildCandidateChoice(
                        candidate_ref="plan-item-child-b",
                        objective_sha256=canonical_sha256(child_b_objective),
                    ),
                ),
                proposed_model_option_refs=("model:child",),
                exact_requested_tranche=BudgetVector(child_lease_ms=1),
            )
        }
    )
    environment = environment_factory(tmp_path, prompt_payload=prompt)
    payload = decode_managed_provider_text(_managed_progress_text())

    provider_runtime_module._validate_managed_provider_step_proposal(
        payload,
        environment.prepared,
        prompt,
    )


def test_autonomous_turn_accepts_direct_terminal_action(
    tmp_path: Path,
    environment_factory,
) -> None:
    prompt = _canonical_prompt()
    output = {
        "data": {
            "text": canonical_json_bytes(
                {
                    "kind": "terminal",
                    "proposal": {
                        "disposition": "completed",
                        "summary": "The autonomous task is complete.",
                        "acceptance_review": [
                            {
                                "review_note": "I checked the result against the criterion.",
                            }
                        ],
                        "self_review": "The result is complete and contains no invalid output.",
                    },
                }
            ).decode("utf-8"),
            "finish_reason": "stop",
            "provider_response_id": "response-autonomous-terminal",
        },
        "artifacts": [],
        "usage": None,
    }
    environment = environment_factory(
        tmp_path,
        prompt_payload=prompt,
        output=output,
    )

    result = _dispatch(environment)
    inspection = environment.executor.inspect_attempt(
        execution_id=environment.execution_id,
        step_id=environment.prepared.step.step_id,
        attempt_id=environment.attempt_id,
    )

    assert result.state == "completed"
    assert environment.harness.calls == 1
    assert inspection.terminal_receipt is not None
    assert inspection.terminal_receipt.failure is None
    assert inspection.terminal_receipt.result_artifact is not None
    envelope = ProviderCanonicalResultEnvelope.model_validate_json(
        environment.task_store.read_artifact(
            environment.execution_id,
            inspection.terminal_receipt.result_artifact,
        )
    )
    assert envelope.provider_output is not None


def test_unauthorized_consultation_bypass_is_provider_protocol_rejection(
    tmp_path: Path,
    environment_factory,
) -> None:
    from tests.yichen_llm_workbench.v2.test_consultation import _draft

    output = {
        "data": {
            "text": canonical_json_bytes(
                {
                    "kind": "consultation",
                    "proposal": _draft().model_dump(mode="json"),
                }
            ).decode("utf-8"),
            "finish_reason": "stop",
            "provider_response_id": "response-unauthorized-consultation",
        },
        "artifacts": [],
        "usage": None,
    }
    environment = environment_factory(
        tmp_path,
        output=output,
        prompt_payload=_canonical_prompt(),
    )

    result = _dispatch(environment)
    inspection = environment.executor.inspect_attempt(
        execution_id=environment.execution_id,
        step_id=environment.prepared.step.step_id,
        attempt_id=environment.attempt_id,
    )

    assert result.state == "completed"
    assert inspection.terminal_receipt is not None
    assert inspection.terminal_receipt.failure is not None
    assert (
        inspection.terminal_receipt.failure.failure_code
        == "provider_protocol_failed"
    )


def _physical_provider_registration(
    *,
    credential_bound: bool = False,
) -> ProviderRuntimeRouteRegistration:
    credential_ref = (
        "credential.workbench.channel." + "a" * 32
        if credential_bound
        else None
    )
    credential_generation = 3 if credential_bound else 0
    provider_ref = "provider-secure" if credential_bound else "provider-local"
    binding = PrivateRouteBinding(
        channel_id="channel-secure" if credential_bound else "channel-local",
        provider_id=provider_ref,
        model_id="chat-model",
        adapter_id="openai" if credential_bound else "ollama",
        definition_fingerprint="a" * 64,
        credential_ref=credential_ref,
        credential_generation=credential_generation,
    )
    route = FrozenRouteSnapshot(
        route_topology_revision=1,
        settings_revision=1,
        admission_task_settings_sha256="8" * 64,
        model_option_ref="model:local-chat",
        reasoning_option_ref="reasoning:standard",
        provider_ref=provider_ref,
        private_route_fingerprint=binding.fingerprint(),
        credential_ref=credential_ref,
        credential_generation=credential_generation,
        configured_target_context_tokens=8_192,
        capability=CapabilityDisclosureSnapshot(
            capability_envelope_sha256="4" * 64,
            tool_catalog_sha256="5" * 64,
            disclosed_tool_refs=(),
            disclosure_revision=1,
        ),
    )
    return ProviderRuntimeRouteRegistration(
        route=route,
        private_route_binding=binding,
    )


def test_physical_provider_registration_accepts_distinct_task_policy_snapshots() -> None:
    registration = _physical_provider_registration()
    registry = ProviderRuntimeRouteRegistry((registration,))
    task_route = registration.route.model_copy(
        update={
            "settings_revision": registration.route.settings_revision + 1,
            "reasoning_option_ref": "reasoning:task-specific",
            "configured_target_context_tokens": 4_096,
            "capability": registration.route.capability.model_copy(
                update={
                    "capability_envelope_sha256": "6" * 64,
                    "tool_catalog_sha256": "7" * 64,
                    "disclosure_revision": 2,
                }
            ),
        }
    )

    assert registry.resolve(registration.route) is registration
    assert registry.resolve(task_route) is registration

    task_registration = ProviderRuntimeRouteRegistration(
        route=task_route,
        private_route_binding=registration.private_route_binding,
    )
    task_registry = ProviderRuntimeRouteRegistry((task_registration,))
    assert task_registry.registry_sha256 == registry.registry_sha256
    with pytest.raises(ProviderRuntimeBindingError, match="duplicate physical route"):
        ProviderRuntimeRouteRegistry((registration, task_registration))


def test_physical_provider_registration_rejects_route_and_binding_tampering(
) -> None:
    registration = _physical_provider_registration(credential_bound=True)
    route = registration.route
    registry = ProviderRuntimeRouteRegistry((registration,))
    different_fingerprint = (
        ("0" if route.private_route_fingerprint[0] != "0" else "1")
        + route.private_route_fingerprint[1:]
    )
    tampered_routes = (
        route.model_copy(
            update={"route_topology_revision": route.route_topology_revision + 1}
        ),
        route.model_copy(update={"model_option_ref": "model:tampered"}),
        route.model_copy(update={"provider_ref": "provider-tampered"}),
        route.model_copy(
            update={"private_route_fingerprint": different_fingerprint}
        ),
        route.model_copy(
            update={
                "credential_ref": "credential.workbench.channel." + "b" * 32
            }
        ),
        route.model_copy(update={"credential_generation": 4}),
    )
    for tampered in tampered_routes:
        with pytest.raises(
            ProviderRuntimeBindingError,
            match="management-registered",
        ):
            registry.resolve(tampered)

    resized = route.model_copy(update={"configured_target_context_tokens": 4_096})
    assert resized != route
    assert registry.resolve(resized) is registration

    tampered_binding = registration.private_route_binding.model_copy(
        update={"model_id": "tampered-provider-model"}
    )
    with pytest.raises(ValueError, match="conflicts with frozen route"):
        ProviderRuntimeRouteRegistration(
            route=route,
            private_route_binding=tampered_binding,
        )


def test_binding_is_dormant_by_default() -> None:
    binding = build_provider_runtime_binding()
    assert not binding.active
    with pytest.raises(ProviderRuntimeDormantError):
        binding.require_executor()
    for name in (
        "build_provider_runtime_test_binding",
        "_issue_provider_runtime_binding",
        "_issue_provider_runtime_components",
        "_register_provider_dispatch_executor",
        "_PROVIDER_EXECUTOR_CAPABILITY",
        "_PROVIDER_STARTUP_PORT_CAPABILITY",
        "_PROVIDER_BINDING_CAPABILITY",
        "_ISSUED_TEST_PROVIDER_EXECUTORS",
    ):
        assert not hasattr(provider_runtime_module, name)

    issuer = provider_runtime_module._issue_production_provider_runtime_binding
    assert issuer.__defaults__ is None
    assert set((issuer.__kwdefaults__ or {}).values()) <= {None}
    assert "production" not in inspect.signature(issuer).parameters
    assert "startup_recovery" not in inspect.signature(issuer).parameters
    for cell in issuer.__closure__ or ():
        value = cell.cell_contents
        if inspect.isfunction(value):
            parameters = inspect.signature(value).parameters
            assert "production" not in parameters
            assert "startup_recovery" not in parameters


def test_import_under_pytest_does_not_install_a_physical_test_issuer() -> None:
    assert "pytest" in __import__("sys").modules
    assert not hasattr(
        provider_runtime_module,
        "build_provider_runtime_test_binding",
    )
    assert not hasattr(
        provider_runtime_module,
        "_issue_provider_runtime_components",
    )
    assert not hasattr(
        provider_runtime_module,
        "_provider_runtime_test_harness",
    )








def _protocol_correction_output(*, valid: bool) -> dict[str, Any]:
    return {
        "data": {
            "text": (
                _model_progress_text()
                if valid
                else json.dumps({"kind": "progress"})
            ),
            "finish_reason": "stop",
            "provider_response_id": (
                "response-corrected" if valid else "response-invalid-schema"
            ),
        },
        "artifacts": [],
        "usage": {"input_tokens": 999, "output_tokens": 999},
    }


def _install_protocol_correction_sequence(
    monkeypatch: pytest.MonkeyPatch,
    outputs: list[dict[str, Any]],
) -> None:
    def execute(self, request: Any, _model: Any) -> dict[str, Any]:
        harness = self._harness
        with harness._lock:
            harness.calls += 1
            harness.requests.append(request)
            index = min(harness.calls - 1, len(outputs) - 1)
        harness.entered.set()
        return outputs[index]

    monkeypatch.setattr(_ProviderClient, "execute", execute)


def _enable_protocol_corrections(
    environment: _Environment,
    *,
    limit: int,
) -> None:
    limits = environment.prepared.budget_grant.reservation_limits
    environment.prepared.budget_grant.reservation_limits = limits.model_copy(
        update={"protocol_corrections": limit}
    )



















































































