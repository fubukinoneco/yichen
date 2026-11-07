from __future__ import annotations

import threading
import time
from datetime import datetime, timezone

import pytest

from core.beichen_hub.experience_journal import ExperienceAppendStatus, ExperienceLifecycleStatus
from core.beichen_hub.information_control import InformationDirection, InformationRelation, RelationKind, RuntimeCorrelation, build_final_inbound
from core.beichen_hub.information_control.service import InformationControlService
from core.beichen_hub.information_control.contracts import ProjectionEvidence, ProofEvidence
from core.beichen_hub.xingshi_migration.target import prepare_migration_history

from .test_experience_journal_lifecycle import _request, _service
from .test_information_control_repository import _information, _projections


NOW = datetime(2026, 10, 7, tzinfo=timezone.utc)
OPERATION = "a" * 64
CANDIDATE = "b" * 64


def _history(source):
    identity, governance = _projections()
    previous = None
    for index in range(2):
        info = _information(information_id=f"source-final-{index}", idempotency_key=f"source-{index}",
            direction=InformationDirection.INBOUND, text=f"synthetic imported history {index}")
        if previous is not None:
            info = info.model_copy(update={"relations": (InformationRelation(kind=RelationKind.REPLY,
                reference_id=previous.information_id, reference_revision=previous.final_hash),)})
        final = build_final_inbound(info, received_at=NOW, experience_order=index + 1,
            standardized_at=NOW, identity=identity, governance=governance, source_revision="synthetic-v1",
            runtime=RuntimeCorrelation(run_id=f"source-run-{index}"))
        source.append(InformationControlService._append_request(final))
        previous = final
    return source.page(limit=10).items


def _prepare(source):
    return prepare_migration_history(operation_id=OPERATION, package_id="c" * 64,
        workspace_id="synthetic-target", source_items=_history(source), prepared_at=NOW)


def _append(target, prepared, sources, completion=None, check=lambda: None):
    return target.migration_append_page(operation_id=OPERATION, candidate_sha256=CANDIDATE,
        source_count=2, sources=sources, completion=completion, check_authority=check)


def test_original_m01_pages_preserve_live_receipts_map_ids_and_once_completion(tmp_path):
    source = _service(tmp_path / "source")
    target = _service(tmp_path / "target")
    source.start()
    target.start()
    try:
        prepared = _prepare(source)
        old = target.append(_request("target-active-run", "old target fact with a real receipt"))
        first = _append(target, prepared, prepared.sources[:1])
        ordinary = target.append(_request("ordinary-during-import"))
        final = _append(target, prepared, prepared.sources[1:], prepared.completion)
        after = target.append(_request("ordinary-after-cutover"))
        assert (old.sequence, first["source_receipts"][0]["sequence"], ordinary.sequence,
            final["source_receipts"][0]["sequence"], final["completion_receipt"]["sequence"], after.sequence) == (1, 2, 3, 4, 5, 6)
        assert ordinary.status == after.status == ExperienceAppendStatus.COMMITTED
        assert target.find_receipt(producer_id=old.producer_id, idempotency_key=old.idempotency_key).content_hash == old.content_hash
        assert source.repository.high_watermark() == 2
        target_items = target.page(limit=10).items
        imported0 = target_items[1].envelope.content.inline_snapshot
        imported1 = target_items[3].envelope.content.inline_snapshot
        assert imported1["relations"][0]["reference_id"] == imported0["information_id"]
        assert imported1["relations"][0]["reference_revision"] == imported0["final_hash"]
        assert imported0["runtime"]["run_id"] is None
        assert imported0["extensions"][-1]["value"]["source_runtime"]["run_id"] == "source-run-0"
        repeat = _append(target, prepared, prepared.sources[1:], prepared.completion)
        assert repeat["completion_receipt"]["sequence"] == 5 and target.repository.high_watermark() == 6
        target.stop()
        target.start()
        recovered = target.migration_receipt(operation_id=OPERATION, candidate_sha256=CANDIDATE)
        assert recovered["status"] == "journal_committed" and recovered["completion_receipt"]["sequence"] == 5
        assert recovered["completion_receipt"]["content_hash"] == final["completion_receipt"]["content_hash"]
        with pytest.raises(Exception, match="native coordinator authority"):
            target.append(prepared.completion)
    finally:
        source.stop()
        target.stop()


def test_precommit_authority_loss_rolls_back_mapping_and_restores_normal_append(tmp_path):
    source = _service(tmp_path / "source")
    target = _service(tmp_path / "target")
    source.start()
    target.start()
    try:
        prepared = _prepare(source)
        old = target.append(_request("existing"))
        checks = 0
        def lost_authority():
            nonlocal checks
            checks += 1
            if checks == 2:
                raise TimeoutError("synthetic admission authority expired before commit")
        with pytest.raises(TimeoutError, match="before commit"):
            _append(target, prepared, prepared.sources, prepared.completion, check=lost_authority)
        assert target.migration_receipt(operation_id=OPERATION, candidate_sha256=CANDIDATE) is None
        assert target.repository.high_watermark() == old.sequence
        assert target.append(_request("continues")).sequence == old.sequence + 1
        assert target.status == ExperienceLifecycleStatus.READY
    finally:
        source.stop()
        target.stop()


def test_incomplete_or_changed_history_cannot_commit_completion(tmp_path):
    source = _service(tmp_path / "source")
    target = _service(tmp_path / "target")
    source.start()
    target.start()
    try:
        prepared = _prepare(source)
        with pytest.raises(ValueError, match="cannot precede"):
            _append(target, prepared, prepared.sources[:1], prepared.completion)
        assert target.repository.high_watermark() == 0
        _append(target, prepared, prepared.sources[:1])
        with pytest.raises(ValueError, match="candidate changed"):
            target.migration_append_page(operation_id=OPERATION, candidate_sha256="d" * 64, source_count=2,
                sources=prepared.sources[:1], completion=None, check_authority=lambda: None)
        assert target.repository.high_watermark() == 1
        assert target.append(_request("normal-after-rejection")).sequence == 2
    finally:
        source.stop()
        target.stop()


def test_original_owner_admission_is_bounded_without_pending_or_invented_receipt(tmp_path):
    source = _service(tmp_path / "source")
    target = _service(tmp_path / "target")
    source.start()
    target.start()
    locked = threading.Event()
    release = threading.Event()
    def hold_original_owner():
        with target._database.transaction():
            locked.set()
            release.wait(5)
    worker = threading.Thread(target=hold_original_owner)
    try:
        prepared = _prepare(source)
        worker.start()
        assert locked.wait(2)
        started = time.monotonic()
        with pytest.raises(TimeoutError, match="admission timed out"):
            _append(target, prepared, prepared.sources[:1])
        assert time.monotonic() - started < 3
        release.set()
        worker.join(2)
        assert not worker.is_alive()
        assert target.repository.high_watermark() == 0
        assert target.append(_request("normal-after-timeout")).sequence == 1
        assert target.status == ExperienceLifecycleStatus.READY
    finally:
        release.set()
        if worker.ident is not None:
            worker.join(5)
        source.stop()
        target.stop()


def test_known_proof_references_and_prior_migration_lineage_keep_actual_hash_mapping(tmp_path):
    source, target = _service(tmp_path / "source"), _service(tmp_path / "target")
    source.start(); target.start()
    try:
        originals = _history(source)
        first = originals[0].envelope.content.inline_snapshot
        evidence = (ProjectionEvidence(provider="synthetic-original-proof", evidence_id=first["information_id"], revision=first["final_hash"]),)
        identity, governance = _projections()
        info = _information(information_id="source-final-proof", idempotency_key="source-proof",
            direction=InformationDirection.INBOUND, text="synthetic proof reference")
        info = info.model_copy(update={"source_proof": info.source_proof.model_copy(update={"evidence":
            (ProofEvidence(owner="synthetic-original-proof", evidence_id=first["information_id"], revision=first["final_hash"]),)})})
        final = build_final_inbound(info, received_at=NOW, experience_order=3, standardized_at=NOW,
            identity=identity.model_copy(update={"evidence": evidence}), governance=governance.model_copy(update={"evidence": evidence}), source_revision="synthetic-v1")
        source.append(InformationControlService._append_request(final))
        prepared = prepare_migration_history(operation_id=OPERATION, package_id="c" * 64,
            workspace_id="synthetic-target", source_items=source.page(limit=10).items, prepared_at=NOW)
        target.migration_append_page(operation_id=OPERATION, candidate_sha256=CANDIDATE, source_count=3,
            sources=prepared.sources, completion=prepared.completion, check_authority=lambda: None)
        actual = target.page(limit=10).items
        mapped = actual[0].envelope.content.inline_snapshot
        proof = actual[2].envelope.content.inline_snapshot
        for value in (proof["source_proof"]["evidence"][0], proof["identity"]["evidence"][0], proof["governance"]["evidence"][0]):
            assert value["evidence_id"] == mapped["information_id"] and value["revision"] == mapped["final_hash"]
        second = prepare_migration_history(operation_id="e" * 64, package_id="f" * 64,
            workspace_id="synthetic-next-target", source_items=actual, prepared_at=NOW)
        second_first = second.sources[0].request.envelope.content.inline_snapshot
        assert second_first["extensions"][-1]["value"]["prior_migration"][0]["value"]["source_information_id"] == "source-final-0"
        assert second.sources[1].request.envelope.content.inline_snapshot["relations"][0]["reference_revision"] == second_first["final_hash"]
    finally:
        source.stop(); target.stop()
