from __future__ import annotations

import hashlib
from pathlib import Path

import pytest

from core.yichen_llm_workbench.v2.artifacts import (
    ArtifactDescriptor,
    ArtifactEncoding,
    ArtifactIngress,
    ArtifactIngressService,
    ArtifactSourceKind,
    ArtifactTerminalState,
    DeterministicEnvelopeProjector,
    OUTPUT_PROJECTION_MEDIA_TYPE,
    OutputProjectionPolicy,
    OutputProjectorRegistry,
    ProjectionArtifact,
    ProjectionSurface,
    ProjectorNotRegisteredError,
    SourceUriRedactionPolicy,
    canonicalize_artifact_payload,
    redact_source_uri,
    validate_model_projection_json_schema,
    validate_model_projection_payload,
)
from core.yichen_llm_workbench.v2.contracts import (
    AgentExecutionOwner,
    ArtifactRef,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.store import LedgerEvent, TaskExecutionStore
from tests.yichen_llm_workbench.v2.test_contracts import _main_identity


def _owner(execution_id: str) -> AgentExecutionOwner:
    return AgentExecutionOwner(
        task_execution_id=execution_id,
        identity=_main_identity(),
    )


def _initialize_execution(store: TaskExecutionStore, execution_id: str) -> None:
    event = LedgerEvent.create(
        event_id=f"event:{execution_id}",
        event_type="test.execution_initialized",
        payload={"execution_id": execution_id},
        task_execution_id=execution_id,
        occurred_at_unix_ms=1,
    )
    store.commit(
        execution_id,
        (event,),
        expected_sequence=0,
        expected_generation=0,
        idempotency_key=f"initialize:{execution_id}",
        new_generation=1,
        committed_at_unix_ms=1,
    )


def _registry(
    *,
    model_max_bytes: int = 2_048,
    secondary_model_max_bytes: int = 1_024,
    projector=None,
) -> OutputProjectorRegistry:
    registry = OutputProjectorRegistry()
    registry.register(
        projector_ref="projector:test-envelope",
        projector_revision=1,
        projector=(
            projector if projector is not None else DeterministicEnvelopeProjector()
        ),
        policy=OutputProjectionPolicy.create(
            policy_ref="projection-policy:test",
            policy_revision=1,
            model_max_bytes=model_max_bytes,
            secondary_model_max_bytes=secondary_model_max_bytes,
            ledger_max_bytes=2_048,
            ui_max_bytes=2_048,
            text_head_characters=2_048,
            text_tail_characters=1_024,
        ),
    )
    registry.seal()
    return registry


def _ingress(
    payload,
    *,
    execution_id: str = "task-1",
    source_kind: ArtifactSourceKind = ArtifactSourceKind.TOOL_RESULT,
    encoding: ArtifactEncoding = ArtifactEncoding.UTF8,
    media_type: str = "text/plain",
    terminal_state: ArtifactTerminalState = ArtifactTerminalState.SUCCEEDED,
) -> ArtifactIngress:
    canonical = canonicalize_artifact_payload(payload, encoding=encoding)
    child = source_kind is ArtifactSourceKind.CHILD_RESULT
    return ArtifactIngress(
        execution_id=execution_id,
        owner=_owner(execution_id),
        source_kind=source_kind,
        generation=1,
        created_sequence=9,
        call_ref="call:test-1",
        attempt_ref="attempt:test-1",
        result_ref="result:test-1",
        terminal_state=terminal_state,
        tool_descriptor_ref=(
            "tool:test" if source_kind is ArtifactSourceKind.TOOL_RESULT else None
        ),
        child_assignment_id="assignment:test-1" if child else None,
        child_result_record_id="child-result:test-1" if child else None,
        source_uri=redact_source_uri(
            "https://user:password@example.invalid/private/file?cookie=secret#token",
            policy=SourceUriRedactionPolicy.ORIGIN_AND_DIGEST,
        ),
        media_type=media_type,
        encoding=encoding,
        size_bytes=len(canonical),
        content_sha256=hashlib.sha256(canonical).hexdigest(),
        provenance_ref=f"provenance:{execution_id}",
        projector_ref="projector:test-envelope",
        projector_revision=1,
        acquired_at_unix_ms=123,
    )


@pytest.mark.parametrize(
    "source_kind",
    [ArtifactSourceKind.TOOL_RESULT, ArtifactSourceKind.CHILD_RESULT],
)
def test_200_kib_results_remain_complete_in_the_model_projection(
    tmp_path: Path, source_kind: ArtifactSourceKind
) -> None:
    payload = ("begin\n" + "x" * (200 * 1_024) + "\nend").encode()
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    service = ArtifactIngressService(
        artifact_store=store,
        projector_registry=_registry(),
    )

    bundle = service.ingest_and_project(
        _ingress(payload, source_kind=source_kind), payload
    )

    assert store.read_artifact("task-1", bundle.descriptor.artifact) == payload
    assert bundle.descriptor.artifact.size_bytes > 200 * 1_024
    assert bundle.descriptor.provenance.content_sha256 == hashlib.sha256(
        payload
    ).hexdigest()
    assert bundle.call_result_atomic is True
    assert bundle.model.payload["content_summary"] == {
        "kind": "text",
        "content": payload.decode("utf-8"),
        "content_inlined": True,
    }
    assert bundle.model.secondary_projection is False
    assert bundle.ledger.payload != bundle.model.payload
    assert bundle.ui_diagnostic.payload != bundle.model.payload
    assert len(bundle.lineage_artifact_refs) == 4


def test_json_and_binary_keep_one_canonical_copy_and_safe_projections(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    service = ArtifactIngressService(
        artifact_store=store,
        projector_registry=_registry(),
    )
    structured = {
        "z": [3, 2, 1],
        "api_key": "must-not-project",
        "nested": {"cookie": "also-secret"},
    }
    canonical_json = canonicalize_artifact_payload(
        structured, encoding=ArtifactEncoding.CANONICAL_JSON
    )
    json_bundle = service.ingest_and_project(
        _ingress(
            structured,
            encoding=ArtifactEncoding.CANONICAL_JSON,
            media_type="application/json",
        ),
        structured,
    )
    assert store.read_artifact("task-1", json_bundle.descriptor.artifact) == canonical_json
    assert b"must-not-project" not in store.read_artifact(
        "task-1", json_bundle.model.artifact
    )
    summary = json_bundle.model.payload["content_summary"]
    assert summary["content_inlined"] is True
    assert summary["content"] == {
        "[redacted-fields]": 1,
        "nested": {"[redacted-fields]": 1},
        "z": [3, 2, 1],
    }

    binary = bytes(range(256)) * 800
    binary_bundle = service.ingest_and_project(
        _ingress(
            binary,
            source_kind=ArtifactSourceKind.FILE_RESULT,
            encoding=ArtifactEncoding.BINARY,
            media_type="application/octet-stream",
        ),
        binary,
    )
    assert store.read_artifact("task-1", binary_bundle.descriptor.artifact) == binary
    assert binary_bundle.model.payload["content_summary"]["content_inlined"] is False


@pytest.mark.parametrize(
    ("authorization", "authorization_secrets"),
    [
        ("Authorization: Bearer abc.def", (b"abc.def",)),
        ("Authorization=Basic YQ==", (b"YQ==",)),
        (
            'Authorization: Digest username="alice", nonce="nonce-private", '
            'response="deadbeef"',
            (b"alice", b"nonce-private", b"deadbeef"),
        ),
        (
            "Digest username=alice, response=deadbeef",
            (b"alice", b"deadbeef"),
        ),
    ],
)
def test_source_uri_and_text_secrets_are_redacted_from_all_projections(
    tmp_path: Path,
    authorization: str,
    authorization_secrets: tuple[bytes, ...],
) -> None:
    payload = (
        f"{authorization}\npassword=hunter2 cookie=session-value "
        "C:\\Users\\Alice\\private.txt\npublic result remains available"
    )
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    service = ArtifactIngressService(
        artifact_store=store,
        projector_registry=_registry(),
    )
    bundle = service.ingest_and_project(_ingress(payload), payload)

    assert bundle.descriptor.source_uri is not None
    assert bundle.descriptor.source_uri.redacted_uri == "https://example.invalid"
    encoded_projections = b"".join(
        store.read_artifact("task-1", item.artifact)
        for item in (bundle.model, bundle.ledger, bundle.ui_diagnostic)
    )
    for secret in (*authorization_secrets, b"hunter2", b"session-value", b"Alice"):
        assert secret not in encoded_projections
    assert b"public result remains available" in encoded_projections
    assert store.read_artifact("task-1", bundle.descriptor.artifact) == payload.encode()


def test_model_projection_safety_allows_domain_names_and_https_urls() -> None:
    validate_model_projection_payload(
        {
            "company_name": "Yichen Labs",
            "scientific_name": "Polaris alpha",
            "name": "Mars",
            "primary_key_count": 3,
            "reference_url": "https://example.invalid/workspace/guide?mode=public",
            "selection_reason": (
                "This basic child task can be handled by a basic child agent."
            ),
        }
    )


def test_provider_business_prose_allows_slashes_but_keeps_control_fields_strict() -> None:
    from core.yichen_llm_workbench.v2.provider_work_products import (
        validate_provider_assistant_turn,
    )

    turn = {
        "summary": "Child 槽位/权限不可用时按协议报告。",
        "evidence_refs": [],
        "failure_class": "none",
        "next_actions": ["Compare input/output wording without invoking a tool."],
        "stop_conditions": ["业务正文/自然语言检查完成。"],
        "child_allocations": [],
        "child_result_reviews": [],
        "tool_call": None,
    }
    validate_provider_assistant_turn(turn)
    validate_provider_assistant_turn(
        {
            **turn,
            "tool_call": {
                "descriptor_ref": "tool:test",
                "arguments": {
                    "content": "将读/写作为普通正文写入文档。",
                    "target": "/workspace/provider-authored-target",
                },
            },
        }
    )

    with pytest.raises(ValueError, match="secret"):
        validate_provider_assistant_turn(
            {**turn, "summary": "password=must-not-project"}
        )
    with pytest.raises(ValueError, match="secret"):
        validate_provider_assistant_turn(
            {
                **turn,
                "tool_call": {
                    "descriptor_ref": "tool:test",
                    "arguments": {"content": "password=must-not-project"},
                },
            }
        )
    with pytest.raises(ValueError, match="forbidden"):
        validate_provider_assistant_turn(
            {
                **turn,
                "tool_call": {
                    "descriptor_ref": "tool:test",
                    "arguments": {"execution_id": "private-task"},
                },
            }
        )
    with pytest.raises(ValueError, match="filesystem"):
        validate_provider_assistant_turn(
            {
                **turn,
                "tool_call": {
                    "descriptor_ref": "/workspace/private-tool",
                    "arguments": {"content": "ordinary"},
                },
            }
        )


def test_provider_secondary_projection_requires_bounded_metadata_not_a_trust_flag(
    tmp_path: Path,
) -> None:
    from core.yichen_llm_workbench.v2.provider_work_products import (
        PROVIDER_WORK_PRODUCT_PROJECTOR_REF,
        register_provider_work_product_projector,
    )

    raw = ArtifactRef(
        artifact_ref=f"artifact:{'f' * 64}",
        sha256="f" * 64,
        media_type="application/json",
        size_bytes=1,
    )

    def projection(payload, *, secondary: bool = True) -> ProjectionArtifact:
        encoded = canonical_json_bytes(payload)
        digest = hashlib.sha256(encoded).hexdigest()
        artifact = ArtifactRef(
            artifact_ref=f"artifact:{digest}",
            sha256=digest,
            media_type=OUTPUT_PROJECTION_MEDIA_TYPE,
            size_bytes=len(encoded),
        )
        return ProjectionArtifact(
            surface=ProjectionSurface.MODEL,
            artifact=artifact,
            raw_artifact=raw,
            projector_ref="workbench.provider-work-product.v1",
            projector_revision=1,
            policy_ref="policy:provider-work-product-v1",
            policy_sha256="a" * 64,
            projection_sha256=digest,
            projection_size_bytes=len(encoded),
            secondary_projection=secondary,
            payload=payload,
        )

    bounded = {
        "surface": "model",
        "projection_kind": "deterministic_secondary",
        "primary_projection_sha256": "b" * 64,
        "primary_projection_size_bytes": 2 * 1024 * 1024,
        "top_level_fields": ["result", "surface", "work_product"],
        "truncated": True,
    }
    assert projection(bounded).payload == bounded

    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    registry = OutputProjectorRegistry()
    register_provider_work_product_projector(registry)
    registry.seal()
    service = ArtifactIngressService(
        artifact_store=store,
        projector_registry=registry,
    )
    ingress = _ingress("raw").model_copy(
        update={"projector_ref": PROVIDER_WORK_PRODUCT_PROJECTOR_REF}
    )
    descriptor = service.ingest(ingress, "raw")
    live = service._persist_projection(
        descriptor,
        registry.resolve(descriptor),
        ProjectionSurface.MODEL,
        bounded,
        secondary=True,
    )
    assert live.secondary_projection is True

    with pytest.raises(ValueError, match="shape"):
        projection({**bounded, "summary": "read /workspace/private"})
    with pytest.raises(ValueError, match="shape"):
        service._persist_projection(
            descriptor,
            registry.resolve(descriptor),
            ProjectionSurface.MODEL,
            {**bounded, "summary": "read /workspace/private"},
            secondary=True,
        )
    with pytest.raises(ValueError, match="metadata"):
        projection({**bounded, "primary_projection_size_bytes": 1})
    with pytest.raises(ValueError, match="provider work-product"):
        projection(bounded, secondary=False)


@pytest.mark.parametrize("reject", [False, True])
def test_projection_safety_uses_the_persistence_gate_without_an_outer_rescan(
    tmp_path: Path, monkeypatch, reject: bool,
) -> None:
    import sys
    from core.yichen_llm_workbench.v2 import artifacts as artifacts_module

    payload = "An ordinary public result."
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")

    class CountingProjector:
        def __init__(self) -> None:
            self.calls = 0
            self._delegate = DeterministicEnvelopeProjector()

        def project(self, **kwargs):
            self.calls += 1
            return self._delegate.project(**kwargs)

    projector = CountingProjector()
    service = ArtifactIngressService(
        artifact_store=store, projector_registry=_registry(projector=projector),
    )
    descriptor = service.ingest(_ingress(payload), payload)
    validate = artifacts_module.validate_model_projection_payload
    put = store.put_artifact
    callers: list[str] = []
    writes: list[object] = []

    def checked(value, **kwargs):
        callers.append(sys._getframe(1).f_code.co_name)
        if reject:
            raise ValueError("projection boundary rejected")
        return validate(value, **kwargs)

    def recorded_put(*args, **kwargs):
        writes.append(args)
        return put(*args, **kwargs)

    monkeypatch.setattr(artifacts_module, "validate_model_projection_payload", checked)
    monkeypatch.setattr(store, "put_artifact", recorded_put)
    if reject:
        with pytest.raises(ValueError, match="projection boundary rejected"):
            service.project(descriptor)
        assert writes == []
    else:
        bundle = service.project(descriptor)
        assert bundle.model.payload["content_summary"]["content"] == payload
        assert len(writes) == 3
    assert projector.calls == 1
    assert "project" not in callers
    assert callers == ["_validate_registered_model_payload"]


def test_model_projection_safety_allows_resolved_local_json_schema_refs() -> None:
    validate_model_projection_json_schema(
        {
            "$ref": "#/$defs/lease",
            "$defs": {
                "token": {"type": "string"},
                "lease": {
                    "type": "object",
                    "properties": {
                        "lease_ref": {"$ref": "#/$defs/token"},
                    },
                    "required": ["lease_ref"],
                    "additionalProperties": False,
                }
            },
        }
    )


@pytest.mark.parametrize(
    ("ref_keyword", "schema_ref"),
    [
        ("$ref", "#/$defs/missing"),
        ("$ref", "https://example.invalid/schema.json#/$defs/lease"),
        ("$dynamicRef", "file:///workspace/schema.json#/$defs/lease"),
        ("$recursiveRef", "https://example.invalid/schema.json"),
        ("$ref", "#/..%2Fprivate"),
        ("$ref", "#/$defs/~2invalid"),
        ("$ref", "#/description"),
    ],
)
def test_model_projection_safety_rejects_unresolved_or_nonlocal_schema_refs(
    ref_keyword: str,
    schema_ref: str,
) -> None:
    with pytest.raises(ValueError, match="JSON Schema ref"):
        validate_model_projection_json_schema(
            {
                ref_keyword: schema_ref,
                "description": "A schema description is not a schema target.",
                "$defs": {"lease": {"type": "object"}},
            }
        )


@pytest.mark.parametrize(
    "input_schema",
    [
        {"type": "string", "description": "read /workspace/private next"},
        {"type": "object", "properties": {"authorization": {"type": "string"}}},
        {"type": "string", "default": "api_key=sk-private"},
    ],
)
def test_model_projection_safety_does_not_hide_sensitive_values_in_schemas(
    input_schema,
) -> None:
    with pytest.raises(ValueError, match="forbidden|secret|filesystem"):
        validate_model_projection_json_schema(input_schema)


def test_generic_projection_does_not_trust_an_arbitrary_input_schema_key() -> None:
    with pytest.raises(ValueError, match="filesystem"):
        validate_model_projection_payload(
            {
                "input_schema": {
                    "$ref": "#/$defs/value",
                    "$defs": {"value": {"type": "string"}},
                }
            }
        )


@pytest.mark.parametrize(
    "payload",
    [
        {"agent_id": "main:private"},
        {"agent_name": "private-agent"},
        {"username": "alice"},
        {"source_authority": "controller:b04"},
        {"execution_id": "task:private"},
        {"session_id": "session:private"},
        {"lease_id": "lease:private"},
        {"credential_generation": 7},
        {"private_route_fingerprint_sha256": "a" * 64},
        {"authorization": "Basic dXNlcjpwYXNz"},
        {"service_api_key": "sk-private"},
        {"note": "read /workspace/secret/file next"},
    ],
)
def test_model_projection_safety_rejects_identity_credentials_and_local_paths(
    payload,
) -> None:
    with pytest.raises(ValueError, match="forbidden|secret|filesystem"):
        validate_model_projection_payload(payload)


def test_missing_projector_fails_closed_after_canonical_commit(tmp_path: Path) -> None:
    payload = b"canonical evidence survives missing projection registration"
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    service = ArtifactIngressService(
        artifact_store=store,
        projector_registry=OutputProjectorRegistry(),
    )
    descriptor = service.ingest(_ingress(payload), payload)

    with pytest.raises(ProjectorNotRegisteredError) as raised:
        service.project(descriptor)

    assert raised.value.canonical_artifact == descriptor.artifact
    assert store.read_artifact("task-1", descriptor.artifact) == payload


def test_durable_descriptor_replays_all_ingress_shape_invariants(tmp_path: Path) -> None:
    payload = b"durable descriptor evidence"
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    descriptor = ArtifactIngressService(
        artifact_store=store,
        projector_registry=_registry(),
    ).ingest(_ingress(payload), payload)
    forged = descriptor.model_dump(mode="json")
    forged["terminal_state"] = ArtifactTerminalState.OUTCOME_UNKNOWN.value
    forged["receipt_ref"] = None
    forged["descriptor_sha256"] = canonical_sha256(
        {key: value for key, value in forged.items() if key != "descriptor_sha256"}
    )

    with pytest.raises(ValueError, match="responsibility receipt"):
        ArtifactDescriptor.model_validate_json(canonical_json_bytes(forged))


@pytest.mark.parametrize("crash_stage", ["artifact_committed", "projections_committed"])
def test_crash_windows_recover_idempotently_without_cross_execution_authority(
    tmp_path: Path, crash_stage: str
) -> None:
    payload = b"same bytes, execution-scoped authority"
    store = TaskExecutionStore(tmp_path)
    _initialize_execution(store, "task-1")
    _initialize_execution(store, "task-2")

    def crash(stage: str) -> None:
        if stage == crash_stage:
            raise RuntimeError(stage)

    interrupted = ArtifactIngressService(
        artifact_store=store,
        projector_registry=_registry(),
        fault_injector=crash,
    )
    with pytest.raises(RuntimeError, match=crash_stage):
        interrupted.ingest_and_project(_ingress(payload), payload)

    recovered = ArtifactIngressService(
        artifact_store=TaskExecutionStore(tmp_path),
        projector_registry=_registry(),
    ).ingest_and_project(_ingress(payload), payload)
    other = ArtifactIngressService(
        artifact_store=TaskExecutionStore(tmp_path),
        projector_registry=_registry(),
    ).ingest_and_project(_ingress(payload, execution_id="task-2"), payload)

    assert recovered.descriptor.artifact == other.descriptor.artifact
    assert recovered.descriptor.execution_id == "task-1"
    assert other.descriptor.execution_id == "task-2"
    assert TaskExecutionStore(tmp_path).read_artifact(
        "task-1", recovered.descriptor.artifact
    ) == payload
    assert TaskExecutionStore(tmp_path).read_artifact(
        "task-2", other.descriptor.artifact
    ) == payload
