from __future__ import annotations

from contextlib import ExitStack
from dataclasses import replace
from datetime import datetime, timedelta, timezone
from types import SimpleNamespace

import pytest
from jsonschema import Draft202012Validator
from pydantic import ValidationError

from core.beichen_hub import (
    CapabilitiesConfig,
    CapabilityCatalogSnapshot,
    CapabilityDefinition,
    CapabilityExecutor,
    CapabilityRegistration,
    CapabilityRegistry,
    CompositeContextProvider,
    FoundationCapabilityProvider,
    JsonPersonaStateStore,
    LogicalWorkThreadRef,
    PromptManager,
    PromptingConfig,
    RuntimeStateConfig,
    RuntimeStateService,
    StaticCapabilityProvider,
    ToolCallItem,
    ToolExecutionContext,
    ToolExecutionStatus,
    work_mode_scope_key,
)
from core.beichen_hub.capabilities.execution_evidence import (
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
)
from core.beichen_hub.agent.request_builder import build_agent_request
from core.beichen_hub.contracts import (
    ControlMode,
    CapabilityExposureMode,
    CapabilityInvocationProjection,
    CapabilityInvocationTarget,
    ModelInvocationBinding,
    new_invocation_id,
    new_run_id,
    typed_invocation_parameters,
)
from core.beichen_hub.contracts.agent import AgentPendingToolBatch
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.tool_failure_diagnostics import D3OmissionReason
from core.beichen_hub.contracts.capability import (
    CapabilityProtocolInvocationTarget,
    ProtocolVersionPin,
    build_protocol_invocation_projection,
)
from core.beichen_hub.xingshi_graph.notebook_capabilities import (
    NotebookV3CapabilityProvider,
)
from core.beichen_hub.xingshi_graph.notebook_v3 import (
    SQLiteNotebookV3Repository,
    ThreadLedgerRef,
)
from core.beichen_hub.xingshi_graph.thread_ledger_adapter import (
    NotebookThreadLedgerAdapter,
)
from core.beichen_hub.information_control import (
    GovernanceProjection,
    IdentityProjection,
    LegacyInboundEventAdapter,
    ModelProjectionDescription,
    ModelRole,
    ProjectionEvidence,
    ProjectionStatus,
    build_final_inbound,
    build_model_visible_information,
)
from .runtime_factories import message_event
from .runtime_state_fixtures import legacy_runtime_database


class _StagedCatalogProvider:
    def __init__(self) -> None:
        self.navigation = CapabilityDefinition(
            capability_id="beichen.list_capabilities",
            llm_name="beichen_list_capabilities",
            description="List behavior cards.",
            foundational=True,
        )
        self.leaf = CapabilityDefinition(
            capability_id="example.document.read",
            llm_name="example_document_read",
            description="Read one example document.",
            behavior_path=("资料", "文档", "精读"),
        )

    def snapshot(self, work_mode, control_mode):
        return CapabilityCatalogSnapshot.create(
            generation=7,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[self.navigation, self.leaf],
        )


class _FairnessCatalogProvider:
    def __init__(self) -> None:
        self.navigation = CapabilityDefinition(
            capability_id="beichen.list_capabilities",
            llm_name="beichen_list_capabilities",
            description="List behavior cards.",
            foundational=True,
        )
        self.leaves = tuple(
            CapabilityDefinition(
                capability_id=f"example.fairness.tool{index:02d}",
                llm_name=f"example_fairness_tool_{index:02d}",
                description=f"Fairness test capability {index}.",
                behavior_path=("资料", "公平性", f"工具 {index}"),
            )
            for index in range(9)
        )

    def snapshot(self, work_mode, control_mode):
        return CapabilityCatalogSnapshot.create(
            generation=8,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=control_mode,
            capabilities=[self.navigation, *self.leaves],
        )


class _NoopCapabilityHandler:
    def execute(self, arguments, context):
        del arguments, context
        return {"ok": True}


class _NoopExecutionRecorder:
    def record_tool_execution_request(
        self,
        request,
        *,
        root_event=None,
        replayed=False,
    ):
        del request, root_event, replayed

    def record_tool_execution_result(
        self,
        result,
        *,
        root_event=None,
        internal_error=None,
    ):
        del result, root_event, internal_error

    def record_tool_late_result(self, request, payload, *, root_event=None):
        del request, payload, root_event


def _core_admin_event(event_id: str):
    event = message_event(event_id)
    source = event.source.model_copy(
        update={
            "metadata": {
                # Legacy speaker metadata must not alter Beichen's catalog.
                "authorization": {"role": "core_admin"},
            }
        }
    )
    return event.model_copy(update={"source": source})


def _current_information(event, *, governance_status, administrative_identity=None):
    normalized = LegacyInboundEventAdapter().adapt(event)
    now = datetime.now(timezone.utc)
    identity = IdentityProjection(
        status=ProjectionStatus.RESOLVED,
        revision="identity-r1",
        evidence=(
            ProjectionEvidence(provider="test.identity", evidence_id="person-1"),
        ),
        canonical_subject_id="person-1",
    )
    governance = GovernanceProjection(
        status=governance_status,
        revision="governance-r1",
        evidence=(
            ProjectionEvidence(provider="test.governance", evidence_id="group-1"),
        ),
        administrative_identity=administrative_identity,
    )
    final = build_final_inbound(
        normalized,
        received_at=now,
        experience_order=1,
        standardized_at=now,
        identity=identity,
        governance=governance,
        source_revision="source-r1",
    )
    return build_model_visible_information(
        projection_id="current-capability-authority",
        source=final,
        role=ModelRole.USER,
        content=final.content,
        projection=ModelProjectionDescription(
            projection_version="test-v1",
            purpose="capability-authority-test",
            selected_part_ids=tuple(item.part_id for item in final.content),
            source_revisions=("source-r1", "identity-r1", "governance-r1"),
        ),
    )


@pytest.mark.parametrize(
    ("governance_status", "administrative_identity", "expected_tools"),
    (
        (
            ProjectionStatus.RESOLVED,
            True,
            ["beichen_list_capabilities"],
        ),
        (ProjectionStatus.UNRESOLVED, None, ["beichen_list_capabilities"]),
    ),
)
def test_current_information_authority_does_not_filter_beichen_d0_tools(
    tmp_path,
    governance_status,
    administrative_identity,
    expected_tools,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime-authority"))
    )
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona-authority.json")
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=persona,
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=_StagedCatalogProvider(),
            disclosure_repository=state.capability_disclosures,
        )
        event = message_event("disclosure:current-information-authority")
        frozen = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            current_information=_current_information(
                event,
                governance_status=governance_status,
                administrative_identity=administrative_identity,
            ),
            model_binding=ModelInvocationBinding(
                channel_id="channel-a",
                model_id="model-a",
                configuration_revision=1,
            ),
        )
        assert [item.name for item in frozen.capability_catalog.tools] == expected_tools
    finally:
        state.stop()


def test_d2_stays_reusable_for_later_invocations_and_keeps_exact_scope(
    tmp_path,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime"))
    )
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona.json")
        provider = _StagedCatalogProvider()
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=persona,
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=provider,
            disclosure_repository=state.capability_disclosures,
        )
        event = _core_admin_event("disclosure:next-invocation")
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
        source_catalog = provider.snapshot(work_mode, ControlMode.PROJECT)
        run_id = new_run_id()
        first_invocation_id = new_invocation_id()
        next_invocation_id = new_invocation_id()
        thread = LogicalWorkThreadRef()
        binding = ModelInvocationBinding(
            channel_id="channel-a",
            model_id="model-a",
            configuration_revision=3,
        )
        receipt = state.capability_disclosures.issue_definition_receipt(
            definition=provider.leaf,
            catalog_generation=source_catalog.generation,
            catalog_hash=source_catalog.catalog_hash,
            work_mode=work_mode,
            control_mode=ControlMode.PROJECT,
            run_id=run_id,
            invocation_id=first_invocation_id,
            logical_work_thread=thread,
        )

        same_invocation = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=first_invocation_id,
            logical_work_thread=thread,
            model_binding=binding,
            runtime_generation=11,
        )
        assert [item.name for item in same_invocation.capability_catalog.tools] == [
            "beichen_list_capabilities"
        ]
        assert same_invocation.capability_catalog.d3_omissions == {
            provider.leaf.capability_id: D3OmissionReason.SAME_INVOCATION,
        }

        next_invocation = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=next_invocation_id,
            logical_work_thread=thread,
            model_binding=binding,
            runtime_generation=11,
        )
        assert [item.name for item in next_invocation.capability_catalog.tools] == [
            "beichen_list_capabilities",
            "example_document_read",
        ]
        assert next_invocation.capability_catalog.d3_omissions == {}
        grant = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=next_invocation_id,
            llm_name="example_document_read",
        )
        assert grant is not None
        assert grant.definition_receipt_id == receipt.receipt_id
        assert grant.logical_work_thread_id == thread.thread_id
        assert grant.logical_work_thread_generation == thread.generation
        assert grant.model_generation == 11
        assert grant.configuration_revision == 3

        with pytest.raises(HubRuntimeError):
            state.capability_disclosures.issue_invocation_grant(
                receipt_id=receipt.receipt_id,
                invocation_id=next_invocation_id,
                provider_id="different-provider",
                model_id="model-a",
                model_generation=11,
                configuration_revision=3,
            )

        assert (
            state.capability_disclosures.list_eligible_definition_receipts(
                run_id=run_id,
                logical_work_thread=LogicalWorkThreadRef(),
                work_mode_id=work_mode.definition.mode_id,
                control_mode=ControlMode.PROJECT,
                catalog_generation=source_catalog.generation,
                catalog_hash=source_catalog.catalog_hash,
            )
            == ()
        )
        assert (
            state.capability_disclosures.list_eligible_definition_receipts(
                run_id=run_id,
                logical_work_thread=thread,
                work_mode_id=work_mode.definition.mode_id,
                control_mode=ControlMode.PROJECT,
                catalog_generation=source_catalog.generation,
                catalog_hash="f" * 64,
            )
            == ()
        )
        assert (
            state.capability_disclosures.list_eligible_definition_receipts(
                run_id=run_id,
                logical_work_thread=thread,
                work_mode_id=work_mode.definition.mode_id,
                control_mode=ControlMode.PROJECT,
                catalog_generation=source_catalog.generation,
                catalog_hash=source_catalog.catalog_hash,
                now=receipt.expires_at,
            )
            == ()
        )

        later_invocation_id = new_invocation_id()
        later_invocation = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=later_invocation_id,
            logical_work_thread=thread,
            model_binding=binding,
            runtime_generation=11,
        )
        assert [item.name for item in later_invocation.capability_catalog.tools] == [
            "beichen_list_capabilities",
            "example_document_read",
        ]
        later_grant = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=later_invocation_id,
            llm_name="example_document_read",
        )
        assert later_grant is not None
        assert later_grant.grant_id != grant.grant_id
        assert later_grant.definition_receipt_id == receipt.receipt_id
        assert state.capability_disclosures.revoke_invocation(next_invocation_id) == 1
        assert state.capability_disclosures.revoke_invocation(next_invocation_id) == 0
    finally:
        state.stop()


def test_memory_guides_are_visible_in_direct_and_exact_tools(tmp_path) -> None:
    from core.beichen_hub.capabilities.yichen_gateway import YichenGatewayCapabilityProvider

    class NoHost:
        def request(self, *args, **kwargs):
            raise AssertionError("Describing a memory tool must not query the host")

    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    notebook = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    with ExitStack() as stack:
        for service in (state, notebook):
            service.start()
            stack.callback(service.stop)
        persona = JsonPersonaStateStore(tmp_path / "persona.json")
        disclosures = state.capability_disclosures
        registry = CapabilityRegistry(
            providers=(
                FoundationCapabilityProvider(persona, disclosure_repository=disclosures),
                NotebookV3CapabilityProvider(notebook),
                YichenGatewayCapabilityProvider(NoHost()),
            ),
            persona_store=persona,
            config=CapabilitiesConfig(),
        )
        registry.start()
        stack.callback(registry.stop)
        manager = PromptManager(
            persona_store=persona, tool_navigation_provider=registry,
            disclosure_repository=disclosures,
        )
        event = _core_admin_event("disclosure:memory-tool-guides")
        run_id, thread = new_run_id(), LogicalWorkThreadRef()

        def freeze(invocation_id):
            return manager.freeze(
                root_event=event, trigger_event=event, run_id=run_id,
                invocation_id=invocation_id, logical_work_thread=thread,
                model_binding=ModelInvocationBinding(
                    channel_id="channel-a", model_id="model-a", configuration_revision=3,
                ),
                runtime_generation=11,
            ).capability_catalog

        first_id = new_invocation_id()
        first = freeze(first_id)
        direct = {tool.name: tool for tool in first.tools}
        fields = {
            "current_inner_state", "ideas_and_wishes", "temporary_memo",
            "self_reflection_reference", "interests_and_arrangements", "emotion_calibration",
        }
        setter, clear = direct["xsy_active_note_set"], direct["xsy_active_note_clear"]
        for tool in (setter, clear):
            assert set(tool.parameters["properties"]["field_key"]["enum"]) == fields
        assert all(hint in setter.description for hint in ("临时备忘", "仍未完成", "全部结清", "xsy_active_note_clear"))
        assert set(clear.parameters["properties"]) == {"field_key"}
        assert clear.parameters["required"] == ["field_key"]
        assert clear.parameters["additionalProperties"] is False
        assert all(hint in clear.description for hint in ("未完事项", "xsy_active_note_set", "不清空其他有效笔记"))

        exact_names = ("xingshi_query", "xingshi_get_record", "xingshi_audit_cognition")
        assert set(exact_names).isdisjoint(direct)
        describe = registry.resolve(first, "beichen_describe_capability").handler
        context = SimpleNamespace(
            catalog_snapshot=first, run_id=run_id, invocation_id=first_id,
            root_event=event, logical_work_thread=thread, control_mode=ControlMode.PROJECT,
            work_mode=persona.resolve_work_mode(work_mode_scope_key(event)),
        )
        definitions = {
            name: describe.execute({"name": name, "target_kind": "tool"}, context)["definition"]
            for name in exact_names
        }
        disclosed = {tool.name: tool for tool in freeze(new_invocation_id()).tools}
        for name, definition in definitions.items():
            assert disclosed[name].description == definition["description"]

        query, read, audit = (disclosed[name] for name in exact_names)
        assert all(hint in query.description for hint in ("整串子串匹配", "不是多关键词 OR", "固定入库高水位"))
        cursor = query.parameters["properties"]["cursor"]["description"]
        assert all(
            hint in cursor
            for hint in ("next_cursor", "dataset/query_text/source_path 不变", "offset=0", "省略则显式追新")
        )
        for tool in (query, read):
            assert all(field in tool.description for field in ("read_dataset", "record_id", "modified_at"))
        assert {"dataset", "record_id", "modified_at"} <= set(read.parameters["required"])
        assert set(audit.parameters["properties"]["action"]["enum"]) == {"query", "read"}
        query_guide, _, read_guide = audit.description.partition("action=read")
        assert "action=query" in query_guide and "摘要" in query_guide
        assert "revision_id" in read_guide and "分块" in read_guide


@pytest.mark.parametrize("case", ["schema_limit", "definition_changed", "definition_expired", "other_scope",
                                  "prerequisite_missing", "prerequisite_unavailable"])
def test_assembly_reports_only_observed_d3_omission_facts(tmp_path, monkeypatch, case) -> None:
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona.json")
        provider = _StagedCatalogProvider()
        if case.startswith("prerequisite_"):
            provider.leaf = CapabilityDefinition.model_validate({**provider.leaf.model_dump(),
                "exposure_mode": CapabilityExposureMode.RECEIPT_BOUND,
                "prerequisite_kind": "fixture_condition"})

        def check_prerequisite(kind, thread):
            assert kind == "fixture_condition"
            if case == "prerequisite_unavailable":
                raise RuntimeError("unavailable")
            return False

        manager = PromptManager(config=PromptingConfig(), persona_store=persona,
            tool_navigation_provider=provider, disclosure_repository=state.capability_disclosures,
            receipt_prerequisite_provider=check_prerequisite)
        if case == "schema_limit":
            monkeypatch.setattr(manager, "_MAX_D3_SCHEMA_BYTES", 1)
        event = _core_admin_event("disclosure:observation")
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
        catalog = provider.snapshot(work_mode, ControlMode.PROJECT)
        run_id, thread = new_run_id(), LogicalWorkThreadRef()
        receipt = state.capability_disclosures.issue_definition_receipt(
            definition=provider.leaf.model_copy(update={"description": "Old definition."})
            if case == "definition_changed" else provider.leaf,
            catalog_generation=catalog.generation, catalog_hash=catalog.catalog_hash,
            work_mode=work_mode, control_mode=ControlMode.PROJECT,
            run_id=new_run_id() if case == "other_scope" else run_id,
            invocation_id=new_invocation_id(), logical_work_thread=thread,
        )
        if case == "definition_expired":
            monkeypatch.setattr("core.beichen_hub.prompting.manager.utc_now", lambda: receipt.expires_at)
        frozen = manager.freeze(root_event=event, trigger_event=event, run_id=run_id,
            invocation_id=new_invocation_id(), logical_work_thread=thread,
            model_binding=ModelInvocationBinding(channel_id="channel-a", model_id="model-a"))
        assert provider.leaf.capability_id not in frozen.capability_catalog.provider_capability_ids
        expected = {
            "schema_limit": D3OmissionReason.SCHEMA_LIMIT,
            "definition_changed": D3OmissionReason.DEFINITION_INVALID,
            "definition_expired": D3OmissionReason.DEFINITION_EXPIRED,
            "prerequisite_missing": D3OmissionReason.PREREQUISITE_MISSING,
        }.get(case)
        assert frozen.capability_catalog.d3_omissions == ({provider.leaf.capability_id: expected} if expected else {})
        if case == "other_scope":
            nav = next(item.rendered_content for item in frozen.modules if item.module_id.value == "tool_navigation")
            assert "已精读但本轮未提供" not in nav
        assert state.capability_disclosures.lookup_invocation_grant(
            invocation_id=frozen.invocation_id, llm_name=provider.leaf.llm_name,
        ) is None
    finally:
        state.stop()


def test_d3_omission_metadata_is_bounded_compatible_and_does_not_grant_authority(tmp_path) -> None:
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    provider = _FairnessCatalogProvider()
    work_mode = persona.resolve_work_mode("disclosure-test")
    base = provider.snapshot(work_mode, ControlMode.PROJECT)
    plain = CapabilityCatalogSnapshot.create(generation=base.generation, work_mode_id=base.work_mode_id,
        control_mode=base.control_mode, capabilities=base.capabilities,
        provider_capability_ids=[provider.navigation.capability_id])
    old = plain.model_dump(mode="json")
    assert "d3_omissions" not in old
    assert CapabilityCatalogSnapshot.model_validate(old) == plain
    tool = provider.leaves[0]
    annotated = CapabilityCatalogSnapshot.model_validate({
        **old, "d3_omissions": {tool.capability_id: "invocation_tool_limit"},
    })
    assert annotated.catalog_hash == plain.catalog_hash
    assert annotated.provider_tools_hash == plain.provider_tools_hash
    assert annotated.tools == plain.tools
    pending = AgentPendingToolBatch(invocation_id=new_invocation_id(), work_mode=work_mode,
        calls=[ToolCallItem(tool_name=tool.llm_name, arguments={})], catalog=annotated)
    assert AgentPendingToolBatch.model_validate_json(pending.model_dump_json()).catalog == annotated
    for invalid in (
        {tool.capability_id: "path/with/private/value"},
        {provider.navigation.capability_id: "same_invocation"},
        {"example.outside": "same_invocation"},
        {item.capability_id: "invocation_tool_limit" for item in provider.leaves},
    ):
        with pytest.raises(ValidationError):
            CapabilityCatalogSnapshot.model_validate({**old, "d3_omissions": invalid})


@pytest.mark.parametrize("describe_succeeds", [True, False])
def test_yichen_search_describe_discloses_invoke_only_in_a_later_invocation(
    tmp_path,
    describe_succeeds,
) -> None:
    from core.beichen_hub.capabilities.yichen_gateway import (
        CURRENT_CAPABILITIES_TOOL_ID,
        DESCRIBE_OPERATION,
        MODULE_COMMANDS_TOOL_ID,
        SEARCH_OPERATION,
        WORKBENCH_TASK_SUBMIT_TOOL_ID,
        YichenGatewayCapabilityProvider,
    )
    from .test_yichen_gateway_capabilities import FakeBridge, request

    class DescribeBridge(FakeBridge):
        def request(self, run_id, operation, payload):
            if operation == SEARCH_OPERATION and payload.get("query") in {
                WORKBENCH_TASK_SUBMIT_TOOL_ID, MODULE_COMMANDS_TOOL_ID
            }:
                response = super().request(run_id, operation, payload)
                return {**response, "tools": [], "packages": [], "total": 0}
            if (
                operation == DESCRIBE_OPERATION
                and payload["tool_id"] == CURRENT_CAPABILITIES_TOOL_ID
            ):
                return super().request(run_id, operation, payload)
            if operation == DESCRIBE_OPERATION and not describe_succeeds:
                return {"definition": None}
            response = super().request(run_id, operation, payload)
            if operation == DESCRIBE_OPERATION:
                if payload["tool_id"] == "yichen.resource.read":
                    response["definition"]["input_schema"] = {
                        "type": "object",
                        "properties": {
                            "criteria": {
                                "type": "array",
                                "items": {"type": "string"},
                            }
                        },
                        "required": ["criteria"],
                        "additionalProperties": False,
                    }
                else:
                    response["definition"]["input_schema"] = {
                        "type": "object",
                        "properties": {
                            "lease": {
                                "type": "object",
                                "properties": {
                                    "generation": {"type": "integer"},
                                },
                                "required": ["generation"],
                                "additionalProperties": False,
                            }
                        },
                        "required": ["lease"],
                        "additionalProperties": False,
                    }
            return response

    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime-yichen"))
    )
    state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona-yichen.json")
    bridge = DescribeBridge("ready")
    provider = YichenGatewayCapabilityProvider(
        bridge,
        disclosure_repository_provider=lambda: state.capability_disclosures,
    )
    registry = CapabilityRegistry(
        providers=(provider,),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=persona,
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=registry,
            disclosure_repository=state.capability_disclosures,
        )
        event = _core_admin_event("disclosure:yichen-progressive")
        run_id = new_run_id()
        thread = LogicalWorkThreadRef()
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))

        def freeze(invocation_id):
            return manager.freeze(
                root_event=event,
                trigger_event=event,
                run_id=run_id,
                invocation_id=invocation_id,
                logical_work_thread=thread,
                model_binding=ModelInvocationBinding(
                    channel_id="channel-a",
                    model_id="model-a",
                    configuration_revision=3,
                ),
                runtime_generation=11,
            )

        def context(invocation_id, frozen):
            return SimpleNamespace(
                run_id=run_id,
                invocation_id=invocation_id,
                logical_work_thread=thread,
                work_mode=work_mode,
                control_mode=ControlMode.PROJECT,
                catalog_snapshot=frozen.capability_catalog,
                confirmation_grant=None,
            )

        entry_id = new_invocation_id()
        entry = freeze(entry_id)
        assert [tool.name for tool in entry.capability_catalog.tools] == [
            "yichen_current_capabilities"
        ]
        current = registry.resolve(
            entry.capability_catalog, "yichen_current_capabilities"
        )
        entry_context = context(entry_id, entry)
        entry_request = request({}).model_copy(
            update={
                "run_id": run_id,
                "invocation_id": entry_id,
                "capability_id": current.definition.capability_id,
                "llm_name": current.definition.llm_name,
            }
        )
        assert current.guard is not None
        current.guard.evaluate(entry_request, current.definition, entry_context)
        current.handler.execute({}, entry_context)
        assert [tool.name for tool in freeze(entry_id).capability_catalog.tools] == [
            "yichen_current_capabilities"
        ]
        first_id = new_invocation_id()
        first = freeze(first_id)
        assert {tool.name for tool in first.capability_catalog.tools} == {
            "yichen_current_capabilities", "yichen_search_tools", "yichen_describe_tool"
        }
        registry.resolve(
            first.capability_catalog, "yichen_search_tools"
        ).handler.execute(
            {"query": "yichen.resource.read"},
            context(first_id, first),
        )
        second_id = new_invocation_id()
        second = freeze(second_id)
        describe = registry.resolve(second.capability_catalog, "yichen_describe_tool")
        assert (
            "beichen.yichen.invoke_tool"
            not in second.capability_catalog.provider_capability_ids
        )
        if describe_succeeds:
            for index in range(7):
                describe.handler.execute(
                    {"tool_id": f"yichen.test.tool_{index}"},
                    context(second_id, second),
                )
            describe.handler.execute(
                {"tool_id": "yichen.resource.read"},
                context(second_id, second),
            )
            describe.handler.execute(
                {"tool_id": "yichen.browser.open"},
                context(second_id, second),
            )
            invoke_definition = next(
                item
                for item in registry.snapshot(
                    work_mode, ControlMode.PROJECT
                ).capabilities
                if item.capability_id == "beichen.yichen.invoke_tool"
            )
            state.capability_disclosures.issue_definition_receipt(
                definition=invoke_definition,
                catalog_generation=second.capability_catalog.generation,
                catalog_hash=second.capability_catalog.catalog_hash,
                work_mode=work_mode,
                control_mode=ControlMode.PROJECT,
                run_id=run_id,
                invocation_id=second_id,
                logical_work_thread=thread,
            )
        else:
            with pytest.raises(HubRuntimeError):
                describe.handler.execute(
                    {"tool_id": "yichen.resource.read"},
                    context(second_id, second),
                )
        assert (
            "beichen.yichen.invoke_tool"
            not in freeze(second_id).capability_catalog.provider_capability_ids
        )
        third_id = new_invocation_id()
        third = freeze(third_id)
        grant = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=third_id,
            llm_name="yichen_invoke_tool",
        )
        if describe_succeeds:
            assert registry.resolve(third.capability_catalog, "yichen_invoke_tool")
            assert "yichen_invoke_tool" in {
                tool.name for tool in third.capability_catalog.tools
            }
            assert grant is not None
            assert grant.logical_work_thread_id == thread.thread_id
            assert grant.invocation_projection is not None
            assert len(grant.invocation_projection.targets) == 8
            provider_tool = next(
                tool
                for tool in third.capability_catalog.tools
                if tool.name == "yichen_invoke_tool"
            )
            assert provider_tool == grant.invocation_projection.provider_tool
            assert third.capability_catalog.provider_tools_hash == (
                CapabilityCatalogSnapshot.calculate_provider_tools_hash(
                    provider_capability_ids=(
                        third.capability_catalog.provider_capability_ids
                    ),
                    tools=third.capability_catalog.tools,
                )
            )
            validator = Draft202012Validator(provider_tool.parameters)
            assert not list(
                validator.iter_errors(
                    {
                        "call": {
                            "tool_id": "yichen.resource.read",
                            "arguments": {"criteria": ["first"]},
                        }
                    }
                )
            )
            assert not list(
                validator.iter_errors(
                    {
                        "call": {
                            "tool_id": "yichen.browser.open",
                            "arguments": {"lease": {"generation": 1}},
                        }
                    }
                )
            )
            assert list(
                validator.iter_errors(
                    {
                        "call": {
                            "tool_id": "yichen.resource.read",
                            "arguments": {"criteria": {"item": ["first"]}},
                        }
                    }
                )
            )
            assert list(
                validator.iter_errors(
                    {
                        "call": {
                            "tool_id": "yichen.browser.open",
                            "arguments": {"lease": {"generation": "1"}},
                        }
                    }
                )
            )
            assert list(
                validator.iter_errors(
                    {
                        "call": {
                            "tool_id": "yichen.resource.read",
                            "arguments": {"lease": {"generation": 1}},
                        }
                    }
                )
            )
            retried = freeze(third_id)
            assert retried.capability_catalog.provider_tools_hash == (
                third.capability_catalog.provider_tools_hash
            )
            assert retried.capability_catalog.tools == third.capability_catalog.tools

            caller = ToolExecutionCallerBinding(
                origin_kind=ToolExecutionOriginKind.MODEL,
                run_id=run_id,
                invocation_id=third_id,
                source_adapter=event.source.adapter,
                source_instance_id=event.source.instance_id,
                logical_thread_id=thread.thread_id,
                logical_thread_generation=thread.generation,
                thread_bound=True,
            )
            execution_context = ToolExecutionContext(
                run_id=run_id,
                invocation_id=third_id,
                event_id=event.event_id,
                source=event.source,
                actor=event.actor,
                session=event.session,
                control_mode=ControlMode.PROJECT,
                work_mode=work_mode,
                work_mode_scope_key=work_mode_scope_key(event),
                catalog_snapshot=third.capability_catalog,
                reply_target=event.reply_target,
                cancellation_check=lambda: False,
                logical_work_thread=thread,
                runtime_generation=11,
                model_generation=11,
                root_event=event,
                caller_binding=caller,
                invocation_grants={"yichen_invoke_tool": grant},
                provider_invocation_admitted_at=datetime.now(timezone.utc),
                model_configuration_revision=3,
            )
            executor = CapabilityExecutor(
                registry=registry,
                recorder=_NoopExecutionRecorder(),
                repository=state.tool_executions,
            )
            executor.start()
            try:
                executed = executor.execute_ordered(
                    [
                        ToolCallItem(
                            tool_name="yichen_invoke_tool",
                            arguments={
                                "call": {
                                    "tool_id": "yichen.resource.read",
                                    "arguments": {"criteria": ["first"]},
                                }
                            },
                            provider_call_id="provider-yichen-typed-1",
                        )
                    ],
                    catalog=third.capability_catalog,
                    context=execution_context,
                ).results[0]
                assert executed.status == ToolExecutionStatus.SUCCEEDED, (
                    executed.error_code,
                    executed.error_message,
                    executed.output,
                )
                wrong_invocation_id = new_invocation_id()
                wrong_scope = replace(
                    execution_context,
                    invocation_id=wrong_invocation_id,
                    caller_binding=caller.model_copy(
                        update={"invocation_id": wrong_invocation_id},
                    ),
                )
                operations_before = len(bridge.calls)
                denied = executor.execute_ordered(
                    [
                        ToolCallItem(
                            tool_name="yichen_invoke_tool",
                            arguments={
                                "call": {
                                    "tool_id": "yichen.resource.read",
                                    "arguments": {"criteria": ["first"]},
                                }
                            },
                            provider_call_id="provider-yichen-typed-wrong-scope",
                        )
                    ],
                    catalog=third.capability_catalog,
                    context=wrong_scope,
                ).results[0]
                assert denied.status == ToolExecutionStatus.DENIED
                assert denied.error_code == "HUB-CAPABILITY-CATALOG-MISMATCH"
                assert len(bridge.calls) == operations_before
            finally:
                executor.stop()
        else:
            assert grant is None
            assert (
                "beichen.yichen.invoke_tool"
                not in third.capability_catalog.provider_capability_ids
            )
    finally:
        registry.stop()
        state.stop()


@pytest.mark.parametrize("submit_state", ["ready", "hidden", "describe_failed"])
def test_current_registry_enables_next_invocation_direct_workbench_submission(
    tmp_path, submit_state,
) -> None:
    from core.beichen_hub.capabilities.yichen_gateway import (
        CURRENT_CAPABILITIES_TOOL_ID,
        DESCRIBE_OPERATION,
        INVOKE_OPERATION,
        MODULE_COMMANDS_TOOL_ID,
        PREPARE_OPERATION,
        SEARCH_OPERATION,
        WORKBENCH_TASK_BIND_OPERATION,
        WORKBENCH_TASK_SUBMIT_TOOL_ID,
        YichenGatewayCapabilityProvider,
    )
    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
    from .test_yichen_gateway_capabilities import FakeBridge

    submit_schema = {
        "type": "object",
        "properties": {
            "goal": {"type": "string"},
            "acceptance_contract": {"type": "object"},
            "host_revision": {"type": "integer", "const": 17},
        },
        "required": ["goal", "acceptance_contract", "host_revision"],
        "additionalProperties": False,
    }
    local_task_id = "batk_" + "1" * 32
    timeline = []

    class Bridge(FakeBridge):
        def __init__(self):
            super().__init__("ready")
            self.prepared = {}
            self.host_expiry = int(datetime.now(timezone.utc).timestamp() * 1000) + 20_000

        def request(self, run_id, operation, payload):
            response = super().request(run_id, operation, payload)
            if operation == SEARCH_OPERATION and payload["query"] == WORKBENCH_TASK_SUBMIT_TOOL_ID:
                if submit_state == "hidden":
                    return {**response, "tools": [], "packages": [], "total": 0}
            if operation == DESCRIBE_OPERATION:
                if payload["tool_id"] == WORKBENCH_TASK_SUBMIT_TOOL_ID:
                    if submit_state == "describe_failed":
                        raise SidecarHostGatewayError("yichen.tool_gateway_unavailable")
                    response["definition"]["input_schema"] = submit_schema
                if payload["tool_id"] == MODULE_COMMANDS_TOOL_ID:
                    response["definition"]["input_schema"] = {
                        "type": "object",
                        "properties": {"module_id": {"type": "string"}},
                        "required": ["module_id"], "additionalProperties": False,
                    }
                response["receipt"]["expires_at_unix_ms"] = self.host_expiry
            if operation == PREPARE_OPERATION:
                preparation_id = "prepared-" + str(payload["invocation_id"])
                self.prepared[preparation_id] = payload["tool_id"]
                response["preparation_id"] = preparation_id
            if operation == WORKBENCH_TASK_BIND_OPERATION:
                timeline.append("host_binding")
                return {
                    "local_task_id": local_task_id,
                    "caller_idempotency_key": "caller-key",
                    "external_task_ref": "external-task-1",
                }
            if operation == INVOKE_OPERATION:
                if self.prepared[payload["preparation_id"]] == CURRENT_CAPABILITIES_TOOL_ID:
                    return {"status": "succeeded", "output": {
                        "content": "yichen.workbench.task_submit shortcut example",
                    }}
                timeline.append("host_submit")
                return {"status": "succeeded", "output": {
                    "operation": "llm.task.submit.result",
                    "local_task_id": local_task_id, "admitted": True,
                    "disposition": "accepted", "lifecycle_state": "running",
                    "retryable": False, "retry_after_unix_ms": None,
                    "display": None, "error": None,
                }}
            return response

    def create_waiting_task(**values):
        assert values["task_id"] == local_task_id
        assert values["task_kind"] == "workbench_task"
        assert values["wait_seconds"] is None
        timeline.append("beichen_registered")
        return SimpleNamespace(task_id=local_task_id)

    bridge = Bridge()
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime")))
    state.start()
    persona = JsonPersonaStateStore(tmp_path / "persona.json")
    registry = CapabilityRegistry(
        providers=(YichenGatewayCapabilityProvider(
            bridge,
            agent_task_registry_provider=lambda: SimpleNamespace(create_waiting_task=create_waiting_task),
            disclosure_repository_provider=lambda: state.capability_disclosures,
        ),),
        persona_store=persona, config=CapabilitiesConfig(),
    )
    registry.start()
    executor = CapabilityExecutor(
        registry=registry, recorder=_NoopExecutionRecorder(), repository=state.tool_executions,
    )
    executor.start()
    try:
        manager = PromptManager(
            config=PromptingConfig(), persona_store=persona,
            context_retriever=CompositeContextProvider(), tool_navigation_provider=registry,
            disclosure_repository=state.capability_disclosures,
        )
        event = _core_admin_event("disclosure:workbench-shortcut")
        run_id, thread = new_run_id(), LogicalWorkThreadRef()
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))

        def freeze(invocation_id):
            return manager.freeze(
                root_event=event, trigger_event=event, run_id=run_id,
                invocation_id=invocation_id, logical_work_thread=thread,
                model_binding=ModelInvocationBinding(
                    channel_id="offline", model_id="fake-model", configuration_revision=3,
                ), runtime_generation=11,
            )

        def context(invocation_id, frozen):
            grant = state.capability_disclosures.lookup_invocation_grant(
                invocation_id=invocation_id, llm_name="yichen_invoke_tool",
            )
            return ToolExecutionContext(
                run_id=run_id, invocation_id=invocation_id, event_id=event.event_id,
                source=event.source, actor=event.actor, session=event.session,
                control_mode=ControlMode.PROJECT, work_mode=work_mode,
                work_mode_scope_key=work_mode_scope_key(event), catalog_snapshot=frozen.capability_catalog,
                reply_target=event.reply_target, cancellation_check=lambda: False,
                logical_work_thread=thread, runtime_generation=11, model_generation=11,
                root_event=event, caller_binding=ToolExecutionCallerBinding(
                    origin_kind=ToolExecutionOriginKind.MODEL, run_id=run_id,
                    invocation_id=invocation_id, source_adapter=event.source.adapter,
                    source_instance_id=event.source.instance_id, logical_thread_id=thread.thread_id,
                    logical_thread_generation=thread.generation, thread_bound=True,
                ), invocation_grants={"yichen_invoke_tool": grant} if grant else {},
                provider_invocation_admitted_at=datetime.now(timezone.utc), model_configuration_revision=3,
            )

        entry_id = new_invocation_id()
        entry = freeze(entry_id)
        assert [tool.name for tool in entry.capability_catalog.tools] == ["yichen_current_capabilities"]
        current = executor.execute_ordered(
            [ToolCallItem(tool_name="yichen_current_capabilities", arguments={}, provider_call_id="current")],
            catalog=entry.capability_catalog, context=context(entry_id, entry),
        ).results[0]
        assert current.status == ToolExecutionStatus.SUCCEEDED, current.error_message
        shortcuts = {item["tool_id"]: item for item in current.output["output"]["shortcuts"]}
        assert shortcuts[WORKBENCH_TASK_SUBMIT_TOOL_ID]["status"] == (
            "ready" if submit_state == "ready" else "unavailable"
        )
        assert "yichen_invoke_tool" not in {tool.name for tool in freeze(entry_id).capability_catalog.tools}
        next_id = new_invocation_id()
        next_prompt = freeze(next_id)
        assert {tool.name for tool in next_prompt.capability_catalog.tools} == {
            "yichen_current_capabilities", "yichen_search_tools", "yichen_describe_tool", "yichen_invoke_tool",
        }
        grant = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=next_id, llm_name="yichen_invoke_tool",
        )
        assert grant is not None and grant.invocation_projection is not None
        targets = {target.tool_id: target for target in grant.invocation_projection.targets}
        call = {"call": {"tool_id": WORKBENCH_TASK_SUBMIT_TOOL_ID, "arguments": {
            "goal": "complete delegated task", "acceptance_contract": {}, "host_revision": 17,
        }}}
        validator = Draft202012Validator(grant.invocation_projection.provider_tool.parameters)
        if submit_state != "ready":
            assert WORKBENCH_TASK_SUBMIT_TOOL_ID not in targets
            assert list(validator.iter_errors(call))
            assert timeline == []
            return
        assert targets[WORKBENCH_TASK_SUBMIT_TOOL_ID].input_schema == submit_schema
        assert not list(validator.iter_errors(call))
        assert shortcuts[WORKBENCH_TASK_SUBMIT_TOOL_ID]["expires_at_unix_ms"] <= bridge.host_expiry
        issued = state.capability_disclosures.list_eligible_definition_receipts(
            run_id=run_id, logical_work_thread=thread, work_mode_id=work_mode.definition.mode_id,
            control_mode=ControlMode.PROJECT, catalog_generation=next_prompt.capability_catalog.generation,
            catalog_hash=next_prompt.capability_catalog.catalog_hash,
        )
        assert all(
            receipt.expires_at.timestamp() * 1000 <= bridge.host_expiry
            for receipt in issued if receipt.invocation_target is not None
        )
        submitted = executor.execute_ordered(
            [ToolCallItem(tool_name="yichen_invoke_tool", arguments=call, provider_call_id="direct-submit")],
            catalog=next_prompt.capability_catalog, context=context(next_id, next_prompt),
        ).results[0]
        assert submitted.status == ToolExecutionStatus.SUCCEEDED, submitted.error_message
        assert submitted.output["output"]["admitted"] is True
        assert submitted.output["output"]["local_task_id"] == local_task_id
        assert timeline == ["host_binding", "beichen_registered", "host_submit"]
        assert [operation for _, operation, _ in bridge.calls[-5:]] == [
            SEARCH_OPERATION, DESCRIBE_OPERATION, PREPARE_OPERATION,
            WORKBENCH_TASK_BIND_OPERATION, INVOKE_OPERATION,
        ]
    finally:
        executor.stop()
        registry.stop()
        state.stop()


def test_protocol_d2_uses_protocol_id_without_definition_hash(tmp_path) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime-protocol"))
    )
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona-protocol.json")
        event = _core_admin_event("disclosure:protocol")
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
        adapter = CapabilityDefinition(
            capability_id="beichen.sequence.run_protocol",
            llm_name="beichen_sequence_run_protocol",
            description="Run one previously described ability protocol.",
            input_schema={"type": "object", "properties": {"protocol_id": {"type": "string"}},
                          "required": ["protocol_id"], "additionalProperties": False},
        )
        catalog = CapabilityCatalogSnapshot.create(
            generation=9,
            work_mode_id=work_mode.definition.mode_id,
            control_mode=ControlMode.PROJECT,
            capabilities=[adapter],
        )
        receipt = state.capability_disclosures.issue_protocol_receipt(
            protocol_id="example.protocol_a",
            # Shape-only repository fixture; real author lifecycles obtain this from the owner.
            protocol_pin=ProtocolVersionPin(ref_id="example.protocol_a", version="fixture-1", definition_hash="a" * 64),
            catalog_generation=catalog.generation,
            catalog_hash=catalog.catalog_hash,
            work_mode=work_mode,
            control_mode=ControlMode.PROJECT,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            logical_work_thread=LogicalWorkThreadRef(),
        )

        assert receipt.target_kind.value == "ability_protocol"
        assert receipt.target_id == "example.protocol_a"
        assert receipt.definition_hash is None
        assert receipt.protocol_pin is not None
        assert "definition_hash" not in receipt.model_dump(
            mode="json", exclude_none=True
        )

        grant = state.capability_disclosures.issue_invocation_grant(
            receipt_id=receipt.receipt_id,
            invocation_id=new_invocation_id(),
            provider_id="provider-a",
            model_id="model-a",
            model_generation=1,
            configuration_revision=1,
            invocation_definition=adapter,
            invocation_projection=build_protocol_invocation_projection(
                definition=adapter, targets=[CapabilityProtocolInvocationTarget(
                    protocol_id=receipt.target_id, definition_receipt_id=receipt.receipt_id,
                    protocol_pin=receipt.protocol_pin)]),
        )
        assert grant.capability_id == adapter.capability_id
        assert grant.definition_hash == adapter.definition_hash
    finally:
        state.stop()


@pytest.mark.parametrize(("has_tool", "has_protocol", "capacity"), [
    (True, True, 8), (True, False, 8), (False, True, 8), (True, True, 1),
])
def test_prompt_composes_exact_tool_and_protocol_projections(tmp_path, monkeypatch, has_tool, has_protocol, capacity):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona.json")
        event = _core_admin_event("disclosure:parallel-projections")
        mode = persona.resolve_work_mode(work_mode_scope_key(event))
        invoke = CapabilityDefinition(capability_id="beichen.yichen.invoke_tool", llm_name="yichen_invoke_tool",
            description="Invoke one exact YiChen tool.")
        protocol = CapabilityDefinition(capability_id="beichen.sequence.run_protocol", llm_name="beichen_sequence_run_protocol",
            description="Run a pinned protocol.", input_schema={"type": "object",
                "properties": {"protocol_id": {"type": "string"}}, "required": ["protocol_id"], "additionalProperties": False})
        catalog = CapabilityCatalogSnapshot.create(generation=9, work_mode_id=mode.definition.mode_id,
            control_mode=ControlMode.PROJECT, capabilities=[invoke, protocol], provider_capability_ids=[])
        repo = state.capability_disclosures
        run_id, thread, first, next_id = new_run_id(), LogicalWorkThreadRef(), new_invocation_id(), new_invocation_id()
        owner = {"catalog_generation": catalog.generation, "catalog_hash": catalog.catalog_hash, "work_mode": mode,
                 "control_mode": ControlMode.PROJECT, "run_id": run_id, "invocation_id": first, "logical_work_thread": thread}
        if has_tool:
            target = CapabilityInvocationTarget(tool_id="yichen.browser.open", definition_hash="b" * 64,
                catalog_generation=7, catalog_hash="a" * 64, input_schema={"type": "object",
                    "properties": {"generation": {"type": "integer"}}, "required": ["generation"], "additionalProperties": False})
            repo.issue_definition_receipt(definition=invoke, invocation_target=target, **owner)
        if has_protocol:
            repo.issue_protocol_receipt(protocol_id="fixture.protocol", protocol_pin=ProtocolVersionPin(
                ref_id="fixture.protocol", version="fixture-1", definition_hash="c" * 64), **owner)
        manager = PromptManager(config=PromptingConfig(), persona_store=persona, disclosure_repository=repo)
        monkeypatch.setattr(manager, "_MAX_D3_TOOLS_PER_INVOCATION", capacity)
        args = {"catalog": catalog, "run_id": run_id, "invocation_id": next_id, "logical_work_thread": thread,
                "work_mode": mode, "control_mode": ControlMode.PROJECT, "model_binding": ModelInvocationBinding(
                    channel_id="fixture-provider", model_id="fixture-model", configuration_revision=1),
                "runtime_generation": 1, "enabled": True}
        result = manager._bind_d3_provider_tools(**args)
        expected = ({invoke.llm_name} if has_tool else set()) | ({protocol.llm_name} if has_protocol and capacity > 1 else set())
        assert {tool.name for tool in result.tools} == expected
        assert result.catalog_hash == catalog.catalog_hash
        assert CapabilityCatalogSnapshot.model_validate(result.model_dump(mode="json")).provider_tools_hash == result.provider_tools_hash
        for tool in result.tools:
            grant = repo.lookup_invocation_grant(invocation_id=next_id, llm_name=tool.name)
            assert grant.invocation_projection.provider_tool == tool
        if has_tool and has_protocol and capacity == 1:
            assert result.d3_omissions[protocol.capability_id] == D3OmissionReason.TOOL_LIMIT
            assert repo.lookup_invocation_grant(invocation_id=next_id, llm_name=protocol.llm_name) is None
        retry = manager._bind_d3_provider_tools(**args)
        assert retry.tools == result.tools and retry.provider_tools_hash == result.provider_tools_hash
    finally:
        state.stop()


def test_typed_invocation_metadata_is_hash_verified(tmp_path) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime-typed-hash"))
    )
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona-typed-hash.json")
        event = _core_admin_event("disclosure:typed-hash")
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
        definition = CapabilityDefinition(
            capability_id="beichen.yichen.invoke_tool",
            llm_name="yichen_invoke_tool",
            description="Invoke one frozen YiChen target.",
        )
        target = CapabilityInvocationTarget(
            tool_id="yichen.browser.open",
            definition_hash="b" * 64,
            catalog_generation=7,
            catalog_hash="a" * 64,
            input_schema={
                "type": "object",
                "properties": {"generation": {"type": "integer"}},
                "required": ["generation"],
                "additionalProperties": False,
            },
        )
        provider_tool = definition.to_tool_definition().model_copy(
            update={"parameters": typed_invocation_parameters([target])}
        )
        projection = CapabilityInvocationProjection(
            targets=(target,), provider_tool=provider_tool
        )
        run_id = new_run_id()
        receipt = state.capability_disclosures.issue_definition_receipt(
            definition=definition,
            catalog_generation=3,
            catalog_hash="c" * 64,
            work_mode=work_mode,
            control_mode=ControlMode.PROJECT,
            run_id=run_id,
            invocation_id=new_invocation_id(),
            logical_work_thread=LogicalWorkThreadRef(),
            invocation_target=target,
        )
        grant = state.capability_disclosures.issue_invocation_grant(
            receipt_id=receipt.receipt_id,
            invocation_id=new_invocation_id(),
            provider_id="provider-a",
            model_id="model-a",
            model_generation=1,
            configuration_revision=1,
            invocation_projection=projection,
        )
        assert grant.invocation_projection == projection

        with state._database.transaction() as connection:
            connection.execute(
                "UPDATE capability_invocation_grants "
                "SET invocation_projection_sha256 = ? WHERE grant_id = ?",
                ("0" * 64, grant.grant_id),
            )
        with pytest.raises(HubRuntimeError) as captured:
            state.capability_disclosures.lookup_invocation_grant(
                invocation_id=grant.invocation_id,
                llm_name=grant.llm_name,
            )
        assert captured.value.code == "beichen.capability_disclosure_invalid"

        corrupt_receipt = state.capability_disclosures.issue_definition_receipt(
            definition=definition,
            catalog_generation=3,
            catalog_hash="c" * 64,
            work_mode=work_mode,
            control_mode=ControlMode.PROJECT,
            run_id=run_id,
            invocation_id=new_invocation_id(),
            logical_work_thread=None,
            invocation_target=target,
        )
        with state._database.transaction() as connection:
            connection.execute(
                "UPDATE capability_definition_receipts "
                "SET invocation_target_sha256 = ? WHERE receipt_id = ?",
                ("0" * 64, corrupt_receipt.receipt_id),
            )
        with pytest.raises(HubRuntimeError) as captured:
            state.capability_disclosures.list_eligible_definition_receipts(
                run_id=run_id,
                logical_work_thread=None,
                work_mode_id=work_mode.definition.mode_id,
                control_mode=ControlMode.PROJECT,
                catalog_generation=3,
                catalog_hash="c" * 64,
            )
        assert captured.value.code == "beichen.capability_disclosure_invalid"
    finally:
        state.stop()


def test_runtime_state_v22_migrates_typed_disclosure_columns_and_old_rows(
    tmp_path,
) -> None:
    data_directory = tmp_path / "runtime-v22-typed"
    data_directory.mkdir(parents=True)
    path = data_directory / "runtime_state.sqlite3"
    with legacy_runtime_database(path, version=22) as connection:
        connection.execute(
            """
            INSERT INTO capability_definition_receipts(
                receipt_id, target_kind, target_id, llm_name, definition_hash,
                catalog_generation, catalog_hash, work_mode_id, control_mode,
                origin_run_id, origin_invocation_id, issued_at, expires_at,
                status, revision, pinned_refs
            ) VALUES(?, 'tool', ?, ?, ?, 1, ?, 1, 'project', ?, ?, ?, ?,
                     'issued', 1, 0)
            """,
            (
                "capd2_" + "1" * 32,
                "example.read",
                "example_read",
                "b" * 64,
                "a" * 64,
                "run_" + "2" * 32,
                "inv_" + "3" * 32,
                datetime.now(timezone.utc).isoformat(),
                (datetime.now(timezone.utc) + timedelta(minutes=5)).isoformat(),
            ),
        )

    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(data_directory))
    )
    state.start()
    try:
        row = state._database.read_one(
            "SELECT * FROM capability_definition_receipts WHERE receipt_id = ?",
            ("capd2_" + "1" * 32,),
        )
        assert row is not None
        assert row["invocation_target_json"] is None
        assert row["invocation_target_sha256"] is None
        assert state.capability_disclosures._decode_d2(row).invocation_target is None
    finally:
        state.stop()
    # Opening an already-current database proves the migration is idempotent.
    restarted = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(data_directory))
    )
    restarted.start()
    restarted.stop()


def test_pending_d2_receipt_gets_d3_before_reusable_promoted_receipts(
    tmp_path, monkeypatch,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime-fairness"))
    )
    state.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona-fairness.json")
        provider = _FairnessCatalogProvider()
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=persona,
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=provider,
            disclosure_repository=state.capability_disclosures,
        )
        event = _core_admin_event("disclosure:pending-before-promoted")
        work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
        source_catalog = provider.snapshot(work_mode, ControlMode.PROJECT)
        run_id = new_run_id()
        description_invocation_id = new_invocation_id()
        thread = LogicalWorkThreadRef()
        binding = ModelInvocationBinding(
            channel_id="channel-a",
            model_id="model-a",
            configuration_revision=3,
        )
        receipts = [
            state.capability_disclosures.issue_definition_receipt(
                definition=definition,
                catalog_generation=source_catalog.generation,
                catalog_hash=source_catalog.catalog_hash,
                work_mode=work_mode,
                control_mode=ControlMode.PROJECT,
                run_id=run_id,
                invocation_id=description_invocation_id,
                logical_work_thread=thread,
            )
            for definition in provider.leaves
        ]
        first_issued_at = datetime.now(timezone.utc) - timedelta(minutes=1)
        with state._database.transaction() as connection:
            for index, receipt in enumerate(receipts):
                connection.execute(
                    "UPDATE capability_definition_receipts "
                    "SET issued_at = ? WHERE receipt_id = ?",
                    (
                        (first_issued_at + timedelta(seconds=index)).isoformat(),
                        receipt.receipt_id,
                    ),
                )

        original_lookup = state.capability_disclosures.list_eligible_definition_receipts
        observed = []

        def count_lookup(**scope):
            observed.append(scope)
            return original_lookup(**scope)

        monkeypatch.setattr(state.capability_disclosures, "list_eligible_definition_receipts", count_lookup)
        first_d3_invocation_id = new_invocation_id()
        first = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=first_d3_invocation_id,
            logical_work_thread=thread,
            model_binding=binding,
            runtime_generation=11,
        )
        first_request = build_agent_request(root_event=event, run_id=run_id,
            assembly=manager.assemble_frozen(first, persist_snapshot=False))
        assert first_request.tools == first.capability_catalog.tools
        assert [item.name for item in first_request.tools] == [
            "beichen_list_capabilities", *(f"example_fairness_tool_{index:02d}" for index in range(8)),
        ]
        first_navigation = next(module.rendered_content for module in first.modules
                                if module.module_id.value == "tool_navigation")
        assert "本轮已提供的普通工具：" + "、".join(item.name for item in first_request.tools[1:]) in first_navigation
        assert "已精读但本轮未提供：example_fairness_tool_08。未提供不等于权限被拒" in first_navigation
        assert "example_fairness_tool_08（本轮工具数已满" in first_navigation
        assert first.capability_catalog.d3_omissions == {
            provider.leaves[8].capability_id: D3OmissionReason.TOOL_LIMIT,
        }
        assert len(observed) == 1

        next_d3_invocation_id = new_invocation_id()
        next_invocation = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=run_id,
            invocation_id=next_d3_invocation_id,
            logical_work_thread=thread,
            model_binding=binding,
            runtime_generation=11,
        )
        assert "example_fairness_tool_08" in {
            item.name for item in next_invocation.capability_catalog.tools
        }
        next_navigation = next(module.rendered_content for module in next_invocation.modules
                               if module.module_id.value == "tool_navigation")
        next_provided = next(line for line in next_navigation.splitlines() if line.startswith("本轮已提供的普通工具："))
        assert "example_fairness_tool_08" in next_provided
        assert "已精读但本轮未提供：example_fairness_tool_08" not in next_navigation
        assert manager.assemble_frozen(first, persist_snapshot=False).snapshot.system_prompt == first_request.input.messages[0].content[0].text
        assert len(observed) == 2
        pending_grant = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=next_d3_invocation_id,
            llm_name="example_fairness_tool_08",
        )
        assert pending_grant is not None
        assert pending_grant.definition_receipt_id == receipts[8].receipt_id

        reused_grant = state.capability_disclosures.lookup_invocation_grant(
            invocation_id=next_d3_invocation_id,
            llm_name="example_fairness_tool_00",
        )
        assert reused_grant is not None
        assert reused_grant.definition_receipt_id == receipts[0].receipt_id
    finally:
        state.stop()


def test_notebook_tools_are_direct_without_receipt_prerequisite(
    tmp_path,
    monkeypatch,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path / "runtime-ledger"))
    )
    notebook = SQLiteNotebookV3Repository(tmp_path / "notebook.sqlite3")
    state.start()
    notebook.start()
    try:
        persona = JsonPersonaStateStore(tmp_path / "persona-ledger.json")
        notebook_provider = NotebookV3CapabilityProvider(notebook)
        registry = CapabilityRegistry(
            providers=(
                FoundationCapabilityProvider(
                    persona,
                    disclosure_repository=state.capability_disclosures,
                ),
                notebook_provider,
                StaticCapabilityProvider(
                    "fixture.non-ledger-receipt",
                    (
                        CapabilityRegistration(
                            definition=CapabilityDefinition(
                                capability_id="beichen.schedule.cancel",
                                llm_name="beichen_schedule_cancel",
                                description="Cancel a schedule fixture.",
                            ),
                            handler=_NoopCapabilityHandler(),
                        ),
                    ),
                ),
            ),
            persona_store=persona,
            config=CapabilitiesConfig(),
        )
        registry.start()
        try:
            adapter = NotebookThreadLedgerAdapter(notebook)
            manager = PromptManager(
                config=PromptingConfig(),
                persona_store=persona,
                context_retriever=CompositeContextProvider(),
                tool_navigation_provider=registry,
                disclosure_repository=state.capability_disclosures,
                receipt_prerequisite_provider=(adapter.receipt_prerequisite_state),
            )
            event = _core_admin_event("disclosure:active-ledger")
            thread = LogicalWorkThreadRef()
            notebook_ref = ThreadLedgerRef(
                str(thread.thread_id),
                thread.generation,
            )
            notebook.ensure_thread_container(
                outbox_id="create-ledger-container",
                thread_ref=notebook_ref,
                idempotency_key="create-ledger-container",
                source_run_id="run-ledger-container",
            )
            binding = ModelInvocationBinding(
                channel_id="channel-a",
                model_id="model-a",
                configuration_revision=3,
            )
            run_id = new_run_id()

            empty = manager.freeze(
                root_event=event,
                trigger_event=event,
                run_id=run_id,
                invocation_id=new_invocation_id(),
                logical_work_thread=thread,
                model_binding=binding,
                runtime_generation=11,
            )
            empty_names = {item.name for item in empty.capability_catalog.tools}
            assert {
                "xsy_ledger_write",
                "xsy_ledger_query",
                "xsy_ledger_clear",
                "xsy_active_note_read",
                "xsy_active_note_set",
                "xsy_active_note_clear",
                "xsy_active_note_history",
            } <= empty_names

            registrations = {
                item.definition.llm_name: item for item in notebook_provider.load()
            }
            tool_context = SimpleNamespace(logical_work_thread=thread)
            created = registrations["xsy_ledger_write"].handler.execute(
                {
                    "goal": "完成多步骤资料整理",
                    "next_step": "读取资料并核对结果",
                },
                tool_context,
            )["task"]

            # An input interaction resumes the same physical Run and logical
            # thread. A later ordinary message would be a new thread and must
            # not inherit this ledger authority merely from session history.
            resume_run_id = run_id
            active_invocation_id = new_invocation_id()
            work_mode = persona.resolve_work_mode(work_mode_scope_key(event))
            source_catalog = registry.snapshot(work_mode, ControlMode.PROJECT)
            ledger_query_definition = next(
                item
                for item in source_catalog.capabilities
                if item.capability_id == "xsy.notebook.ledger_query"
            )
            issue_grant = state.capability_disclosures.issue_invocation_grant
            raced = False

            def issue_with_equivalent_concurrent_winner(**kwargs):
                nonlocal raced
                if not raced:
                    raced = True
                    competing_receipt = (
                        state.capability_disclosures.issue_definition_receipt(
                            definition=ledger_query_definition,
                            catalog_generation=source_catalog.generation,
                            catalog_hash=source_catalog.catalog_hash,
                            work_mode=work_mode,
                            control_mode=ControlMode.PROJECT,
                            run_id=resume_run_id,
                            invocation_id=new_invocation_id(),
                            logical_work_thread=thread,
                        )
                    )
                    issue_grant(
                        receipt_id=competing_receipt.receipt_id,
                        invocation_id=kwargs["invocation_id"],
                        provider_id=kwargs["provider_id"],
                        model_id=kwargs["model_id"],
                        model_generation=kwargs["model_generation"],
                        configuration_revision=kwargs["configuration_revision"],
                    )
                return issue_grant(**kwargs)

            monkeypatch.setattr(
                state.capability_disclosures,
                "issue_invocation_grant",
                issue_with_equivalent_concurrent_winner,
            )
            active = manager.freeze(
                root_event=event,
                trigger_event=event,
                run_id=resume_run_id,
                invocation_id=active_invocation_id,
                logical_work_thread=thread,
                model_binding=binding,
                runtime_generation=11,
            )
            tools = {item.name: item for item in active.capability_catalog.tools}
            assert {
                "xsy_ledger_write",
                "xsy_ledger_query",
                "xsy_ledger_clear",
            } <= set(tools)
            request_input_description = tools["beichen_request_input"].description
            assert "沿同一 Run 和逻辑线程恢复" in request_input_description
            assert "不以最终回复代替" in request_input_description
            assert "beichen_schedule_cancel" not in tools
            for name in (
                "xsy_ledger_query",
                "xsy_ledger_clear",
            ):
                assert (
                    state.capability_disclosures.lookup_invocation_grant(
                        invocation_id=active_invocation_id,
                        llm_name=name,
                    )
                    is None
                )

            repeated = manager.freeze(
                root_event=event,
                trigger_event=event,
                run_id=resume_run_id,
                invocation_id=active_invocation_id,
                logical_work_thread=thread,
                model_binding=binding,
                runtime_generation=11,
            )
            assert {item.name for item in repeated.capability_catalog.tools} >= {
                "xsy_ledger_query",
                "xsy_ledger_clear",
            }

            assert active.context.selected == []
            grants = {
                name: state.capability_disclosures.lookup_invocation_grant(
                    invocation_id=active_invocation_id,
                    llm_name=name,
                )
                for name in ("xsy_ledger_query",)
            }
            assert all(grant is None for grant in grants.values())
            caller = ToolExecutionCallerBinding(
                origin_kind=ToolExecutionOriginKind.MODEL,
                run_id=resume_run_id,
                invocation_id=active_invocation_id,
                source_adapter=event.source.adapter,
                source_instance_id=event.source.instance_id,
                logical_thread_id=thread.thread_id,
                logical_thread_generation=thread.generation,
                thread_bound=True,
            )
            execution_context = ToolExecutionContext(
                run_id=resume_run_id,
                invocation_id=active_invocation_id,
                event_id=event.event_id,
                source=event.source,
                actor=event.actor,
                session=event.session,
                control_mode=ControlMode.PROJECT,
                work_mode=work_mode,
                work_mode_scope_key=work_mode_scope_key(event),
                catalog_snapshot=active.capability_catalog,
                reply_target=event.reply_target,
                cancellation_check=lambda: False,
                logical_work_thread=thread,
                runtime_generation=11,
                model_generation=11,
                root_event=event,
                caller_binding=caller,
                invocation_grants=grants,
                provider_invocation_admitted_at=datetime.now(timezone.utc),
                model_configuration_revision=3,
            )
            executor = CapabilityExecutor(
                registry=registry,
                recorder=_NoopExecutionRecorder(),
                repository=state.tool_executions,
            )
            executor.start()
            try:
                listed = executor.execute_ordered(
                    [
                        ToolCallItem(
                            tool_name="xsy_ledger_query",
                            arguments={},
                            provider_call_id="provider-ledger-list",
                        )
                    ],
                    catalog=active.capability_catalog,
                    context=execution_context,
                ).results[0]
                assert listed.status == ToolExecutionStatus.SUCCEEDED, (
                    listed.error_code,
                    listed.error_message,
                    listed.output,
                )
                assert (
                    listed.output["tasks"][0]["ledger_task_id"]
                    == created["ledger_task_id"]
                )

                fetched = executor.execute_ordered(
                    [
                        ToolCallItem(
                            tool_name="xsy_ledger_query",
                            arguments={"ledger_task_id": created["ledger_task_id"]},
                            provider_call_id="provider-ledger-get",
                        )
                    ],
                    catalog=active.capability_catalog,
                    context=execution_context,
                ).results[0]
                assert fetched.status == ToolExecutionStatus.SUCCEEDED
                assert fetched.output["tasks"][0]["goal"] == "完成多步骤资料整理"
            finally:
                executor.stop()

            wrong_invocation_id = new_invocation_id()
            ledger_query_definition = next(
                item
                for item in source_catalog.capabilities
                if item.capability_id == "xsy.notebook.ledger_query"
            )
            wrong_receipt = state.capability_disclosures.issue_definition_receipt(
                definition=ledger_query_definition,
                catalog_generation=source_catalog.generation,
                catalog_hash=source_catalog.catalog_hash,
                work_mode=work_mode,
                control_mode=ControlMode.PROJECT,
                run_id=resume_run_id,
                invocation_id=new_invocation_id(),
                logical_work_thread=thread,
            )
            issue_grant(
                receipt_id=wrong_receipt.receipt_id,
                invocation_id=wrong_invocation_id,
                provider_id="wrong-channel",
                model_id="model-a",
                model_generation=11,
                configuration_revision=3,
            )
            wrong_scope = manager.freeze(
                root_event=event,
                trigger_event=event,
                run_id=resume_run_id,
                invocation_id=wrong_invocation_id,
                logical_work_thread=thread,
                model_binding=binding,
                runtime_generation=11,
            )
            assert {
                "xsy_ledger_write",
                "xsy_ledger_query",
                "xsy_ledger_clear",
            } <= {item.name for item in wrong_scope.capability_catalog.tools}

            registrations["xsy_ledger_clear"].handler.execute({}, tool_context)
            finished = manager.freeze(
                root_event=event,
                trigger_event=event,
                run_id=resume_run_id,
                invocation_id=new_invocation_id(),
                logical_work_thread=thread,
                model_binding=binding,
                runtime_generation=11,
            )
            finished_names = {item.name for item in finished.capability_catalog.tools}
            assert {
                "xsy_ledger_write",
                "xsy_ledger_query",
                "xsy_ledger_clear",
            } <= finished_names
        finally:
            registry.stop()
    finally:
        notebook.stop()
        state.stop()


@pytest.mark.parametrize("leaf_count", (50, 100, 500))
def test_d0_provider_schema_budget_is_constant_for_large_behavior_trees(
    tmp_path,
    leaf_count: int,
) -> None:
    state = RuntimeStateService(
        config=RuntimeStateConfig(
            data_directory=str(tmp_path / f"runtime-{leaf_count}")
        )
    )
    state.start()
    persona = JsonPersonaStateStore(tmp_path / f"persona-{leaf_count}.json")
    registrations = [
        CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id="beichen.yichen.current_capabilities",
                llm_name="yichen_current_capabilities",
                description="Query the current YiChen capability catalog.",
            ),
            handler=_NoopCapabilityHandler(),
        )
    ]
    registrations.extend(
        CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=f"example.bulk.t{index:03d}",
                llm_name=f"example_bulk_{index:03d}",
                description=f"Synthetic behavior leaf {index}.",
            ),
            handler=_NoopCapabilityHandler(),
        )
        for index in range(leaf_count)
    )
    registry = CapabilityRegistry(
        providers=(
            FoundationCapabilityProvider(persona),
            StaticCapabilityProvider("test.bulk", tuple(registrations)),
        ),
        persona_store=persona,
        config=CapabilitiesConfig(),
    )
    registry.start()
    try:
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=persona,
            context_retriever=CompositeContextProvider(),
            tool_navigation_provider=registry,
            disclosure_repository=state.capability_disclosures,
        )
        event = _core_admin_event(f"disclosure:bulk:{leaf_count}")
        assembly = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
            logical_work_thread=LogicalWorkThreadRef(),
            model_binding=ModelInvocationBinding(
                channel_id="channel-a",
                model_id="model-a",
                configuration_revision=3,
            ),
            runtime_generation=11,
        )
        assert {item.name for item in assembly.capability_catalog.tools} == {
            "beichen_describe_capability",
            "beichen_explore_package",
            "beichen_list_capabilities",
            "beichen_request_input",
            "yichen_current_capabilities",
        }
        assert len(assembly.capability_catalog.tools) == 5
        rendered = "\n".join(module.rendered_content for module in assembly.modules)
        assert "example_bulk_" not in rendered
    finally:
        registry.stop()
        state.stop()
