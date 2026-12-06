from __future__ import annotations

import hashlib
import json
import threading
from types import SimpleNamespace

import pytest
from pydantic import BaseModel, Field

from core.yichen_llm_workbench.v2 import artifacts
from core.yichen_llm_workbench.v2.contracts import ArtifactRef, WorkbenchV2Contract, canonical_json_bytes, canonical_sha256
from core.yichen_llm_workbench.v2.store import store as storage
from core.yichen_llm_workbench.v2.tools import registry as tool_registry
from tests.yichen_llm_workbench.v2.test_artifacts import _ingress, _registry
from tests.yichen_llm_workbench.v2.test_unified_tools import _common_descriptor, _registry_context


class _MemoryArtifacts:
    def __init__(self):
        self.values = {}
        self.reads = 0

    def put_artifact(self, execution_id, content, *, media_type):
        digest = hashlib.sha256(content).hexdigest()
        artifact = ArtifactRef(
            artifact_ref=f"artifact:{digest}", sha256=digest,
            media_type=media_type, size_bytes=len(content),
        )
        self.values[(execution_id, artifact.artifact_ref)] = content
        return artifact

    def read_artifact(self, execution_id, artifact):
        self.reads += 1
        return self.values[(execution_id, artifact.artifact_ref)]


def test_prepared_artifact_snapshots_mutable_models_with_canonical_aliases():
    class MutablePayload(BaseModel):
        values: list[int] = Field(alias="items")

    source = MutablePayload(items=[1, 2])
    expected = canonical_json_bytes(source)
    prepared = artifacts.prepare_artifact_payload(
        source, encoding=artifacts.ArtifactEncoding.CANONICAL_JSON,
    )
    source.values.append(3)
    assert prepared.source is not source
    assert prepared.payload == {"items": [1, 2]}
    assert prepared.encoded == expected == canonical_json_bytes(prepared.payload)


def test_prepared_artifact_only_retains_runtime_accepted_typed_models():
    class TypedPayload(WorkbenchV2Contract):
        values: list[int]

    accepted = TypedPayload(values=[1, 2])
    unaccepted = TypedPayload.model_construct(values=[1, 2])
    prepared = artifacts.prepare_artifact_payload(
        accepted, encoding=artifacts.ArtifactEncoding.CANONICAL_JSON,
    )
    snapshot = artifacts.prepare_artifact_payload(
        unaccepted, encoding=artifacts.ArtifactEncoding.CANONICAL_JSON,
    )
    assert prepared.source is accepted
    assert snapshot.source is not unaccepted
    object.__setattr__(unaccepted, "values", [3])
    assert snapshot.payload == {"values": [1, 2]}
    assert snapshot.encoded == prepared.encoded == canonical_json_bytes(snapshot.payload)


def test_prepared_artifact_reuses_json_without_projection_read_or_parse(monkeypatch):
    payload = {"answer": [1, 2, 3], "nested": [{"authorization": "secret"}]}
    ingress = _ingress(payload, encoding=artifacts.ArtifactEncoding.CANONICAL_JSON,
                       media_type="application/json")
    prepared = artifacts.prepare_artifact_payload(payload, encoding=ingress.encoding)
    payload["answer"].append(4)
    store = _MemoryArtifacts()
    service = artifacts.ArtifactIngressService(artifact_store=store, projector_registry=_registry())

    def forbidden(*args, **kwargs):
        pytest.fail("prepared hot artifact material was decoded or canonicalized again")

    with monkeypatch.context() as patch:
        patch.setattr(artifacts, "canonicalize_artifact_payload", forbidden)
        patch.setattr(artifacts.json, "loads", forbidden)
        bundle = service.ingest_and_project(ingress, prepared)
    assert store.reads == 1  # Persistence verification remains required.
    assert bundle.model.payload["content_summary"]["content"]["answer"] == [1, 2, 3]
    assert bundle.model.payload["content_summary"]["content"]["nested"][0] == {"[redacted-fields]": 1}
    assert artifacts.ProjectedArtifactBundle.model_validate_json(canonical_json_bytes(bundle)) == bundle
    cold = bundle.model.model_dump(mode="json")
    cold["projection_sha256"] = "0" * 64
    with pytest.raises(ValueError, match="projection bytes"):
        artifacts.ProjectionArtifact.model_validate_json(json.dumps(cold))


def test_projection_owner_digest_is_memoized_after_acceptance(monkeypatch):
    payload = b"accepted result"
    service = artifacts.ArtifactIngressService(artifact_store=_MemoryArtifacts(), projector_registry=_registry())
    projection = service.ingest_and_project(_ingress(payload), payload).model
    expected = canonical_sha256(projection)
    from core.yichen_llm_workbench.v2 import contracts

    def forbidden(*args, **kwargs):
        pytest.fail("accepted projection digest was recomputed")

    monkeypatch.setattr(contracts, "canonical_json_bytes", forbidden)
    assert canonical_sha256(projection) == expected


def test_disclosure_hot_reference_reuses_owner_but_cold_reference_validates(monkeypatch):
    descriptor = _common_descriptor()
    calls = []
    original = tool_registry.canonical_sha256

    def count(value):
        calls.append(value)
        return original(value)

    monkeypatch.setattr(tool_registry, "canonical_sha256", count)
    registry, envelope, first = _registry_context(descriptor)
    assert len(calls) == 3
    assert "registry_revision" in calls[0]
    assert "allowed_capability_refs" in calls[1]
    assert "disclosed_descriptors" in calls[2]
    calls.clear()
    disclosure = registry.disclose_step_tools(
        envelope=envelope, step_id="step-2", descriptor_refs=first.descriptor_refs,
        policy_receipt_ref="receipt:next", disclosed_at_unix_ms=100,
    )
    assert len(calls) == 1
    reference = SimpleNamespace(**disclosure.model_dump(exclude={"disclosed_descriptors"}),
                                descriptor_refs=disclosure.descriptor_refs)
    assert registry.accept_referenced_step_disclosure(envelope=envelope, reference=reference) is disclosure
    assert len(calls) == 1
    cold = tool_registry.TaskToolEnvelope.model_validate_json(canonical_json_bytes(envelope))
    calls.clear()
    accepted = registry.accept_referenced_step_disclosure(envelope=cold, reference=reference)
    assert accepted == disclosure
    assert len(calls) == 1
    reference.disclosure_sha256 = "0" * 64
    with pytest.raises(tool_registry.ToolEnvelopeViolation):
        registry.accept_referenced_step_disclosure(envelope=cold, reference=reference)
    for fact, digest_field in (
        (registry.management_snapshot, "registry_sha256"),
        (envelope, "envelope_sha256"),
    ):
        assert type(fact).model_validate_json(canonical_json_bytes(fact)) == fact
        forged = fact.model_dump(mode="json")
        forged[digest_field] = "0" * 64
        with pytest.raises(ValueError, match="digest does not match"):
            type(fact).model_validate_json(json.dumps(forged))


def _epoch():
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
    epoch._artifact_retained_bytes = 0
    epoch._task_artifact_retained_bytes = {}
    return epoch


def test_checkpoint_cache_release_keeps_inflight_owner_and_fences_stale_builders():
    epoch = _epoch()
    persistent = _MemoryArtifacts()
    old_bytes, current_bytes = b"previous prompt", b"current prompt"
    old = persistent.put_artifact("task", old_bytes, media_type="application/prompt")
    current = persistent.put_artifact("task", current_bytes, media_type="application/prompt")
    for artifact, content in ((old, old_bytes), (current, current_bytes)):
        epoch.remember_artifact("task", artifact, content, revision=0)
    in_flight = epoch.cached_artifact("task", old)
    previous_owner, current_owner = object(), object()
    epoch.remember_task_value("task", "prompt", "old", previous_owner,
                              immutable=True, replace_namespace=True, revision=0)
    epoch.remember_task_value("task", "prompt", "current", current_owner,
                              immutable=True, replace_namespace=True, revision=0)
    assert len(epoch._task_values) == 1
    epoch.prune_task_caches("task", namespaces=("prompt",), retained_artifacts=(current,),
                           artifact_media_types=("application/prompt",))
    assert in_flight == old_bytes
    assert persistent.read_artifact("task", old) == old_bytes
    assert epoch.cached_artifact("task", old) is None
    assert epoch.cached_artifact("task", current) == current_bytes
    assert epoch.cache_retention() == {
        "artifact_entries": 1, "artifact_retained_bytes": len(current_bytes), "task_value_entries": 0,
    }
    epoch.remember_artifact("task", old, old_bytes, revision=0)
    assert epoch.cached_artifact("task", old) is None
    epoch.invalidate_task_values("task", include_immutable=True)
    assert epoch.cache_retention() == {
        "artifact_entries": 0, "artifact_retained_bytes": 0, "task_value_entries": 0,
    }
