from __future__ import annotations

import json
import sqlite3
from datetime import timedelta

import pytest

from core.beichen_hub.capabilities.execution_evidence import (
    ToolEffectStage,
    ToolEvidenceTier,
    ToolExecutionCallerBinding,
    ToolExecutionOriginKind,
    ToolResultDeliveryReceipt,
    build_safe_t0,
    render_projection,
)
from core.beichen_hub.capabilities.execution_repository import (
    InMemoryToolExecutionRepository,
)
from core.beichen_hub.contracts import (
    CapabilityInvocationGrant,
    ControlMode,
    ToolExecutionRequest,
    ToolExecutionResult,
    ToolExecutionStatus,
    canonical_json_hash,
    new_invocation_id,
    new_run_id,
    new_tool_call_id,
    utc_now,
)
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.state_store.schema import RUNTIME_STATE_MIGRATIONS


def _request_and_result(output: object = None):
    arguments = {
        "password": "correct horse battery staple",
        "message": (
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz "
            "cookie=session=abcdef1234567890 "
            "path=C:\\Users\\person\\secret.txt "
            "url=https://user:pass@example.test/a?token=secret-value#private"
        ),
        "legacy_blob": "A" * 256,
    }
    request = ToolExecutionRequest(
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
        tool_call_id=new_tool_call_id(),
        provider_call_id="provider-call",
        item_index=0,
        capability_id="test.evidence",
        llm_name="test_evidence",
        arguments=arguments,
        arguments_hash=canonical_json_hash(arguments),
        catalog_generation=1,
        catalog_hash="a" * 64,
    )
    now = utc_now()
    result = ToolExecutionResult(
        execution_id=request.execution_id,
        run_id=request.run_id,
        invocation_id=request.invocation_id,
        tool_call_id=request.tool_call_id,
        provider_call_id=request.provider_call_id,
        item_index=0,
        capability_id=request.capability_id,
        llm_name=request.llm_name,
        status=ToolExecutionStatus.SUCCEEDED,
        output=output if output is not None else {"text": "完整业务结果" * 200},
        catalog_generation=1,
        catalog_hash="a" * 64,
        started_at=now,
        finished_at=now,
    )
    return request, result


def test_caller_binding_does_not_force_non_model_run_identity() -> None:
    binding = ToolExecutionCallerBinding(
        origin_kind=ToolExecutionOriginKind.UI,
        source_adapter="native_frontend",
        source_instance_id="desktop",
        trusted_binding_ref="native-session:123",
    )
    assert binding.run_id is None
    assert binding.invocation_id is None
    with pytest.raises(ValueError, match="model execution requires"):
        ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.MODEL,
            source_adapter="onebot",
            source_instance_id="main",
        )


def test_t0_redacts_secret_values_urls_blobs_and_absolute_paths() -> None:
    request, result = _request_and_result()
    evidence = build_safe_t0(
        request,
        result,
        binding=None,
        effect_stage=ToolEffectStage.RESULT_RECORDED,
        effect_receipt=None,
    )
    rendered = json.dumps(evidence, ensure_ascii=False, sort_keys=True)
    for secret in (
        "correct horse battery staple",
        "abcdefghijklmnopqrstuvwxyz",
        "abcdef1234567890",
        "secret-value",
        "user:pass",
        "C:\\Users\\person\\secret.txt",
        "A" * 256,
    ):
        assert secret not in rendered
    assert "完整业务结果" in rendered


def test_t4_utf8_pages_reconstruct_the_safe_t0_exactly() -> None:
    request, result = _request_and_result()
    evidence = build_safe_t0(
        request,
        result,
        binding=None,
        effect_stage=ToolEffectStage.RESULT_RECORDED,
        effect_receipt=None,
    )
    expected = json.dumps(
        evidence,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
    )
    chunks: list[str] = []
    offset = 0
    while True:
        projection = render_projection(
            evidence,
            ToolEvidenceTier.T4,
            max_bytes=257,
            offset=offset,
        )
        chunks.append(projection.content["text"])
        if projection.next_offset is None:
            break
        assert projection.next_offset > offset
        offset = projection.next_offset
    assert "".join(chunks) == expected


def test_t1_requires_real_provider_delivery_receipt() -> None:
    request, result = _request_and_result({"ok": True})
    repository = InMemoryToolExecutionRepository()
    repository.reserve(request)
    repository.complete(request, result)
    with pytest.raises(ValueError, match="delivery receipt"):
        repository.project_evidence(request.execution_id, ToolEvidenceTier.T1)
    receipt = ToolResultDeliveryReceipt(
        receipt_id="delivery:provider:1",
        execution_id=request.execution_id,
        source_run_id=request.run_id,
        source_invocation_id=request.invocation_id,
        delivered_run_id=request.run_id,
        delivered_invocation_id=new_invocation_id(),
        provider_request_id="provider-request-2",
        delivered_at=utc_now(),
    )
    repository.mark_provider_delivery(receipt)
    projection = repository.project_evidence(
        request.execution_id,
        ToolEvidenceTier.T1,
    )
    assert projection.tier == ToolEvidenceTier.T1
    assert projection.content["provider_delivery"] is None


def test_provider_delivery_allows_cross_run_but_rejects_forged_source() -> None:
    request, result = _request_and_result({"ok": True})
    repository = InMemoryToolExecutionRepository()
    repository.reserve(request)
    repository.complete(request, result)
    receipt = ToolResultDeliveryReceipt(
        receipt_id="delivery:cross-run:1",
        execution_id=request.execution_id,
        source_run_id=request.run_id,
        source_invocation_id=request.invocation_id,
        delivered_run_id=new_run_id(),
        delivered_invocation_id=new_invocation_id(),
        provider_request_id="provider-request-cross-run",
        delivered_at=utc_now(),
    )
    repository.mark_provider_delivery(receipt)
    assert repository.project_evidence(
        request.execution_id,
        ToolEvidenceTier.T1,
    ).tier == ToolEvidenceTier.T1

    other_request, other_result = _request_and_result({"ok": True})
    other_repository = InMemoryToolExecutionRepository()
    other_repository.reserve(other_request)
    other_repository.complete(other_request, other_result)
    forged = ToolResultDeliveryReceipt(
        receipt_id="delivery:forged-source:1",
        execution_id=other_request.execution_id,
        source_run_id=new_run_id(),
        source_invocation_id=other_request.invocation_id,
        delivered_run_id=new_run_id(),
        delivered_invocation_id=new_invocation_id(),
        provider_request_id="provider-request-forged",
        delivered_at=utc_now(),
    )
    with pytest.raises(HubRuntimeError):
        other_repository.mark_provider_delivery(forged)


def test_runtime_v15_migration_extends_existing_execution_table() -> None:
    connection = sqlite3.connect(":memory:")
    try:
        connection.executescript(
            """
            CREATE TABLE tool_executions (
                run_id TEXT NOT NULL,
                tool_call_id TEXT NOT NULL,
                fingerprint TEXT NOT NULL,
                execution_id TEXT NOT NULL,
                reservation_generation INTEGER NOT NULL,
                status TEXT NOT NULL,
                request_codec TEXT NOT NULL,
                request_payload BLOB NOT NULL,
                request_sha256 TEXT NOT NULL,
                request_bytes INTEGER NOT NULL,
                result_codec TEXT,
                result_payload BLOB,
                result_sha256 TEXT,
                result_bytes INTEGER,
                updated_at TEXT NOT NULL,
                PRIMARY KEY(run_id, tool_call_id)
            );
            """
        )
        connection.executescript(RUNTIME_STATE_MIGRATIONS[15])
        columns = {
            row[1] for row in connection.execute("PRAGMA table_info(tool_executions)")
        }
        assert {
            "caller_binding_payload",
            "invocation_grant_payload",
            "effect_stage",
            "delivery_receipt_payload",
            "evidence_payload",
        } <= columns
        assert connection.execute(
            "SELECT name FROM sqlite_master WHERE name = 'capability_invocation_grants'"
        ).fetchone()
    finally:
        connection.close()


def test_sqlite_d3_allows_sixteen_atomic_calls_and_records_each_snapshot(
    tmp_path,
) -> None:
    service = RuntimeStateService(
        config=RuntimeStateConfig(data_directory=str(tmp_path))
    )
    service.start()
    try:
        request, _ = _request_and_result({"ok": True})
        now = utc_now()
        definition_origin_invocation_id = "inv_" + "1" * 32
        grant = CapabilityInvocationGrant(
            grant_id="capd3_" + "3" * 32,
            definition_receipt_id="capd2_" + "2" * 32,
            capability_id=request.capability_id,
            llm_name=request.llm_name,
            definition_hash="d" * 64,
            catalog_generation=request.catalog_generation,
            catalog_hash=request.catalog_hash,
            work_mode_id=1,
            control_mode=ControlMode.PROJECT,
            run_id=request.run_id,
            invocation_id=request.invocation_id,
            provider_id="primary",
            model_id="model",
            model_generation=0,
            configuration_revision=0,
            issued_at=now,
            expires_at=now + timedelta(minutes=5),
            max_uses=16,
        )
        with service._database.transaction() as connection:
            connection.execute(
                """
                INSERT INTO capability_definition_receipts(
                    receipt_id,target_kind,target_id,llm_name,definition_hash,
                    catalog_generation,catalog_hash,work_mode_id,control_mode,
                    origin_run_id,origin_invocation_id,issued_at,expires_at,
                    status,revision,pinned_refs
                ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,'promoted',2,0)
                """,
                (
                    grant.definition_receipt_id,
                    "tool",
                    grant.capability_id,
                    grant.llm_name,
                    grant.definition_hash,
                    grant.catalog_generation,
                    grant.catalog_hash,
                    grant.work_mode_id,
                    grant.control_mode.value,
                    grant.run_id,
                    definition_origin_invocation_id,
                    grant.issued_at.isoformat(),
                    grant.expires_at.isoformat(),
                ),
            )
            connection.execute(
                """
                INSERT INTO capability_invocation_grants(
                    grant_id,definition_receipt_id,capability_id,llm_name,
                    definition_hash,catalog_generation,catalog_hash,
                    work_mode_id,control_mode,run_id,invocation_id,provider_id,
                    model_id,model_generation,configuration_revision,issued_at,
                    expires_at,max_uses,used_count,status,revision,pinned_refs
                ) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,0,'issued',1,0)
                """,
                (
                    grant.grant_id,
                    grant.definition_receipt_id,
                    grant.capability_id,
                    grant.llm_name,
                    grant.definition_hash,
                    grant.catalog_generation,
                    grant.catalog_hash,
                    grant.work_mode_id,
                    grant.control_mode.value,
                    grant.run_id,
                    grant.invocation_id,
                    grant.provider_id,
                    grant.model_id,
                    grant.model_generation,
                    grant.configuration_revision,
                    grant.issued_at.isoformat(),
                    grant.expires_at.isoformat(),
                    grant.max_uses,
                ),
            )
        binding = ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.MODEL,
            run_id=request.run_id,
            invocation_id=request.invocation_id,
            source_adapter="test",
            source_instance_id="main",
        )
        drifted_request = request.model_copy(
            update={
                "execution_id": "exec_" + "d" * 32,
                "tool_call_id": "call_" + "d" * 32,
                "provider_call_id": "provider-drifted",
            }
        )
        with pytest.raises(HubRuntimeError):
            service.tool_executions.reserve_granted(
                drifted_request,
                binding=binding,
                grant=grant.model_copy(update={"model_id": "different-model"}),
                admitted_at=now,
            )
        assert service._database.read_one(
            "SELECT used_count FROM capability_invocation_grants WHERE grant_id = ?",
            (grant.grant_id,),
        )["used_count"] == 0

        requests = []
        for index in range(16):
            current = request.model_copy(
                update={
                    "execution_id": f"exec_{index:032x}",
                    "tool_call_id": f"call_{index:032x}",
                    "provider_call_id": f"provider-{index}",
                    "item_index": index,
                }
            )
            consumed = service.tool_executions.reserve_granted(
                current,
                binding=binding,
                grant=grant,
                admitted_at=now,
            )
            assert consumed.used_count == index + 1
            execution_row = service._database.read_one(
                "SELECT * FROM tool_executions WHERE execution_id = ?",
                (current.execution_id,),
            )
            snapshot = service.tool_executions._decode_invocation_grant(
                execution_row
            )
            assert snapshot is not None
            assert snapshot.used_count == index + 1
            requests.append(current)

        row = service._database.read_one(
            "SELECT * FROM capability_invocation_grants WHERE grant_id = ?",
            (grant.grant_id,),
        )
        assert row["used_count"] == 16
        assert row["status"] == "consumed"
        assert row["consume_execution_id"] == requests[-1].execution_id

        conflicting = request.model_copy(
            update={
                "execution_id": "exec_" + "f" * 32,
                "tool_call_id": "call_" + "f" * 32,
                "provider_call_id": "provider-exhausted",
            }
        )
        with pytest.raises(HubRuntimeError):
            service.tool_executions.reserve_granted(
                conflicting,
                binding=binding,
                grant=grant,
                admitted_at=now,
            )
        assert service._database.read_one(
            "SELECT execution_id FROM tool_executions WHERE execution_id = ?",
            (conflicting.execution_id,),
        ) is None
    finally:
        service.stop()


def test_in_memory_d3_uses_durable_counter_and_rejects_scope_drift() -> None:
    repository = InMemoryToolExecutionRepository()
    request, _ = _request_and_result({"ok": True})
    now = utc_now()
    grant = CapabilityInvocationGrant(
        grant_id="capd3_" + "3" * 32,
        definition_receipt_id="capd2_" + "2" * 32,
        capability_id=request.capability_id,
        llm_name=request.llm_name,
        definition_hash="d" * 64,
        catalog_generation=request.catalog_generation,
        catalog_hash=request.catalog_hash,
        work_mode_id=1,
        control_mode=ControlMode.PROJECT,
        run_id=request.run_id,
        invocation_id=request.invocation_id,
        provider_id="primary",
        model_id="model",
        model_generation=0,
        configuration_revision=0,
        issued_at=now,
        expires_at=now + timedelta(minutes=5),
        max_uses=16,
    )
    binding = ToolExecutionCallerBinding(
        origin_kind=ToolExecutionOriginKind.MODEL,
        run_id=request.run_id,
        invocation_id=request.invocation_id,
        source_adapter="test",
        source_instance_id="main",
    )
    for index in range(3):
        current = request.model_copy(
            update={
                "execution_id": f"exec_{index:032x}",
                "tool_call_id": f"call_{index:032x}",
                "provider_call_id": f"provider-{index}",
                "item_index": index,
            }
        )
        consumed = repository.reserve_granted(
            current,
            binding=binding,
            grant=grant,
            admitted_at=now,
        )
        assert consumed.used_count == index + 1

    drifted = grant.model_copy(update={"model_id": "different-model"})
    rejected = request.model_copy(
        update={
            "execution_id": "exec_" + "e" * 32,
            "tool_call_id": "call_" + "e" * 32,
            "provider_call_id": "provider-drifted",
        }
    )
    with pytest.raises(HubRuntimeError):
        repository.reserve_granted(
            rejected,
            binding=binding,
            grant=drifted,
            admitted_at=now,
        )
