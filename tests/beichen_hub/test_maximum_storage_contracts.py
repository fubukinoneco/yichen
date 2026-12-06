from __future__ import annotations

import base64
import hashlib
import json
import random
from dataclasses import replace
from datetime import datetime, timezone
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import JsonPersonaStateStore, PromptManager, RuntimeStateConfig, RuntimeStateService, SameActorConfirmationPolicy
from core.beichen_hub.contracts import RunDirectiveKind, new_invocation_id
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.errors import HubRuntimeError
from core.beichen_hub.experience_journal import ExperienceAppendStatus, ExperienceDamageDescriptor, ExperienceEntry, ExperienceJournalConfig, ExperienceJournalService
from core.beichen_hub.experience_journal.normalization import _strict_json_bytes
from core.beichen_hub.information_control import InformationControlService
from core.beichen_hub.information_control.contracts import ChannelNormalizedInformation, build_final_inbound
from core.beichen_hub.information_control.state import InformationRecordStatus
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.xingshi_graph.config import XingshiConfig
from core.beichen_hub.xingshi_graph.notebook_v3 import NotebookIncrementalBackupService, NotebookIncrementalRestoreService, SQLiteNotebookV3Repository, ThreadLedgerRef
from core.beichen_hub.xingshi_graph.recorder import XingshiRecorder
from core.llm_core import ChatOutput, ReasoningOutputItem, TextOutputItem

from .test_agent_runner import FakeGateway, build_runtime, core_admin_message_event
from .test_model_result_durable import _fixture


LIMIT = 16 * 1024 * 1024
FROZEN_AT = datetime(2026, 10, 13, tzinfo=timezone.utc)
TAIL = "R7_MAXIMUM_TAIL_\u6613\U0001f642"


def _body(byte_count: int) -> str:
    # A whole-record entropy stream, not a short repeated block that zlib hides.
    prefix = "\u4e2d\U0001f642"
    reserved = len((prefix + TAIL).encode("utf-8"))
    assert byte_count >= reserved
    remaining = byte_count - reserved
    rng = random.Random("r7-maximum-storage-owned-synthetic-v1")
    entropy = base64.b85encode(rng.randbytes(((remaining + 4) // 5) * 4)).decode("ascii")
    result = prefix + entropy[:remaining] + TAIL
    assert len(result.encode("utf-8")) == byte_count
    assert '"' not in result and "\\" not in result
    return result


def _sized(factory, target: int):
    prototype = factory("x")
    overhead = len(_strict_json_bytes(prototype)) - 1
    text = _body(target - overhead)
    value = factory(text)
    raw = _strict_json_bytes(value)
    assert len(raw) == target
    return value, text, raw


def _journal(root: Path) -> ExperienceJournalService:
    return ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(root)))


def _source(root: Path):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(root / "state")))
    journal = _journal(root / "journal")
    state.start()
    journal.start()
    event = core_admin_message_event("r7-maximum-synthetic-source")
    submitted = state.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event), confirmation_policy=SameActorConfirmationPolicy())
    state.run_repository.claim_for_execution(submitted.run_id, generation=1, lease_id="r7-maximum-synthetic-lease")
    information = InformationControlService(state.information_control, journal)
    prepared = information.prepare_inbound(event, submitted.run_id)
    return state, journal, information, event, prepared.final_information


@pytest.mark.parametrize("delta", [-1, 0, 1], ids=["near", "exact", "plus-one"])
def test_maximum_m01_canonical_final_wrapper_and_fragment_contract(tmp_path, record_property, delta):
    state, journal, information, event, original = _source(tmp_path)
    receipt = None
    try:
        channel_values = {name: getattr(original, name) for name in ChannelNormalizedInformation.model_fields}
        channel_values["schema_name"] = ChannelNormalizedInformation.model_fields["schema_name"].default
        channel = ChannelNormalizedInformation.model_validate(channel_values)

        def request_for(text):
            changed = channel.model_copy(update={"content": (channel.content[0].model_copy(update={"text": text}),)})
            final = build_final_inbound(changed, received_at=original.received_at, experience_order=original.experience_order,
                standardized_at=original.standardized_at, identity=original.identity, governance=original.governance,
                source_revision=original.source_revision, runtime=original.runtime)
            return information._append_request(final)

        envelope_json, text, raw = _sized(lambda value: request_for(value).envelope.model_dump(mode="json"), LIMIT + delta)
        request = request_for(text).model_copy(update={"idempotency_key": f"r7-maximum-{delta}"})
        assert request.envelope.model_dump(mode="json") == envelope_json
        before = journal.repository.high_watermark()
        record_property("m01_canonical_bytes", len(raw))
        record_property("text_utf8_bytes", len(text.encode("utf-8")))
        if delta == 1:
            with pytest.raises(HubRuntimeError) as failure:
                journal.append(request)
            assert failure.value.code == "HUB-EXPERIENCE-PAYLOAD-TOO-LARGE"
            assert failure.value.details["durable_status"] == "journal_pending"
            assert journal.repository.high_watermark() == before
            assert journal.find_receipt(producer_id=request.producer_id, idempotency_key=request.idempotency_key) is None
            return

        receipt = journal.append(request)
        assert receipt.status == ExperienceAppendStatus.COMMITTED
        assert receipt.sequence == before + 1
        duplicate = journal.append(request)
        assert duplicate.status == ExperienceAppendStatus.DUPLICATE and duplicate.sequence == receipt.sequence
        entry = journal.get(receipt.entry_id)
        assert isinstance(entry, ExperienceEntry)
        assert entry.envelope.content.inline_snapshot["content"][0]["text"] == text
        row = journal._database.read_one("SELECT payload_codec,payload_bytes,payload_sha256 FROM experience_entries WHERE entry_id=?", (receipt.entry_id,))
        assert row["payload_codec"] == "json+parts.v1" and row["payload_bytes"] == LIMIT + delta
        assert row["payload_sha256"] == hashlib.sha256(raw).hexdigest()
        physical = journal._database.read_one("SELECT count(*) AS count,max(length(payload)) AS largest FROM experience_payload_parts WHERE sequence=?", (receipt.sequence,))
        assert physical["largest"] <= journal.config.max_inline_payload_bytes
        assert physical["count"] > 1
        record_property("m01_part_count", physical["count"])
        record_property("m01_largest_part_bytes", physical["largest"])
        descriptor = journal.source_page(cursor=before, limit=1).items[0]
        assert descriptor.item_type == "payload_descriptor" and descriptor.total_bytes == len(raw)
        identity = {key: getattr(descriptor, key) for key in ("entry_id", "sequence", "content_hash", "payload_sha256", "payload_version")}
        digest = hashlib.sha256()
        offset = 0
        fragments = 0
        tail = b""
        while offset < descriptor.total_bytes:
            fragment = journal.read_payload_fragment(**identity, offset=offset, max_bytes=262144)
            fragment_bytes = fragment.text.encode("utf-8")
            assert fragment.offset == offset and fragment.next_offset == offset + len(fragment_bytes)
            assert 0 < len(fragment_bytes) <= 262144
            assert fragment.fragment_sha256 == hashlib.sha256(fragment_bytes).hexdigest()
            assert fragment.eof == (fragment.next_offset == descriptor.total_bytes)
            digest.update(fragment_bytes)
            tail = (tail + fragment_bytes)[-4096:]
            offset = fragment.next_offset
            fragments += 1
        assert digest.hexdigest() == descriptor.payload_sha256 == row["payload_sha256"]
        assert TAIL.encode("utf-8") in tail
        record_property("source_fragment_count", fragments)
        assert journal.repository.high_watermark() == receipt.sequence
        if delta == 0:
            # Each fault is rolled back in this one owned maximum-size row.
            # The same unchanged positive read is not rerun for every fault.
            for damage in ("missing", "hash", "offset"):
                connection = journal._database._connection
                connection.execute("BEGIN")
                try:
                    middle = connection.execute("SELECT part_index,payload FROM experience_payload_parts WHERE sequence=? ORDER BY part_index LIMIT 1 OFFSET 8", (receipt.sequence,)).fetchone()
                    if damage == "missing":
                        connection.execute("DELETE FROM experience_payload_parts WHERE sequence=? AND part_index=?", (receipt.sequence, middle["part_index"]))
                    else:
                        part = json.loads(bytes(middle["payload"]))
                        part["sha256" if damage == "hash" else "offset"] = "0" * 64 if damage == "hash" else 0
                        connection.execute("UPDATE experience_payload_parts SET payload=? WHERE sequence=? AND part_index=?", (_strict_json_bytes(part), receipt.sequence, middle["part_index"]))
                    assert isinstance(journal.get(receipt.entry_id), ExperienceDamageDescriptor)
                    with pytest.raises(HubRuntimeError):
                        journal.read_payload_fragment(**identity, offset=descriptor.total_bytes - 4096, max_bytes=262144)
                    assert journal.repository.high_watermark() == receipt.sequence
                finally:
                    connection.rollback()
    finally:
        journal.stop()
        state.stop()
    if receipt is not None:
        restarted = _journal(tmp_path / "journal")
        restarted.start()
        try:
            restored = restarted.get(receipt.entry_id)
            assert restored.envelope.content.inline_snapshot["content"][0]["text"] == text
            assert restarted.repository.high_watermark() == receipt.sequence
            assert restarted.append(request).sequence == receipt.sequence
        finally:
            restarted.stop()


@pytest.mark.parametrize("delta", [-1, 0, 1], ids=["near", "exact", "plus-one"])
def test_maximum_terminal_canonical_wrapper_has_independent_admission(tmp_path, record_property, delta):
    state, journal, information, event, source_final = _source(tmp_path)
    evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "trace")))
    evidence.start()
    manager = PromptManager(persona_store=JsonPersonaStateStore(tmp_path / "persona.json"), snapshot_repository=evidence.prompt_snapshots)
    assembly = manager.assemble(root_event=event, trigger_event=event, run_id=source_final.runtime.run_id, invocation_id=new_invocation_id())
    snapshot = assembly.snapshot
    route = SimpleNamespace(channel_id="synthetic-no-model", model_id="synthetic-no-model")

    def invocation_for(text):
        gateway = FakeGateway([ChatOutput(items=[ReasoningOutputItem(text=text), TextOutputItem(text="bounded answer")])])
        invocation = gateway.invoke(SimpleNamespace(request_id="r7-maximum-local-only", route=route), run_id=snapshot.run_id, invocation_id=snapshot.invocation_id, cancellation_check=lambda: False)
        timing = invocation.terminal_event.timing.model_copy(update={"submitted_at": FROZEN_AT, "started_at": FROZEN_AT, "completed_at": FROZEN_AT})
        # The typed adapter accepts items without duplicated legacy text aliases.
        # Runner recovery below separately uses the current to_event_data shape.
        data = {key: value for key, value in invocation.terminal_event.data.items() if key not in {"text", "reasoning"}}
        terminal = invocation.terminal_event.model_copy(update={"timestamp": FROZEN_AT, "timing": timing, "data": data})
        return invocation.model_copy(update={"terminal_event": terminal})

    resume = {"snapshot_id": snapshot.snapshot_id, "work_mode": assembly.work_mode.model_dump(mode="json"),
        "model_binding": None, "route": {"channel_id": route.channel_id, "model_id": route.model_id},
        "budget_reservation": None, "estimated_request_tokens": 1, "invocation_active_milliseconds": 1,
        "provider_model_generation": 1, "read_budget": None}

    def payload_for(text):
        invocation = invocation_for(text)
        return {"result_version": 1, "invocation": invocation.model_dump(mode="json", exclude={"events"}), "resume": resume}

    try:
        # Gateway timestamps outside timestamp are also frozen so sizing is exact.
        payload, text, raw = _sized(payload_for, LIMIT + delta)
        from core.beichen_hub.contracts import TraceCategory, TraceRecord
        record = TraceRecord(category=TraceCategory.MODEL_OUTPUT, name="model.result.terminal_pending", source_component="beichen.agent_runner",
            run_id=snapshot.run_id, invocation_id=snapshot.invocation_id, event_id=event.event_id, snapshot_id=snapshot.snapshot_id, payload=payload)
        record_property("terminal_canonical_bytes", len(raw))
        recorder = XingshiRecorder(evidence.trace_repository)
        if delta == 1:
            with pytest.raises(HubRuntimeError) as failure:
                evidence.trace_repository.save_model_result(record, snapshot_id=snapshot.snapshot_id)
            assert failure.value.code == "HUB-AGENT-MODEL-RESULT-DURABILITY-FAILED"
            assert evidence.trace_database.read_one("SELECT count(*) AS count FROM model_result_pending")["count"] == 0
            return
        evidence.trace_repository.save_model_result(record, snapshot_id=snapshot.snapshot_id)
        evidence.trace_repository.save_model_result(record, snapshot_id=snapshot.snapshot_id)
        row = evidence.trace_database.read_one("SELECT terminal_bytes,terminal_sha256 FROM model_result_pending")
        assert row["terminal_bytes"] == LIMIT + delta and row["terminal_sha256"] == hashlib.sha256(raw).hexdigest()
        stored = evidence.trace_database.read_one("SELECT length(payload) AS bytes FROM trace_records WHERE trace_record_id=?", (record.trace_record_id,))
        record_property("terminal_stored_bytes", stored["bytes"])
        evidence.stop()
        evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "trace")))
        evidence.start()
        recorder = XingshiRecorder(evidence.trace_repository)
        restored = recorder.load_model_result(run_id=snapshot.run_id, invocation_id=snapshot.invocation_id, event_id=event.event_id)
        assert restored["payload"] == payload and restored["status"] == "pending"
        assert restored["payload"]["invocation"]["terminal_event"]["data"]["items"][0]["text"] == text
        if delta == 0:
            before = journal.repository.high_watermark()
            with pytest.raises(HubRuntimeError) as failure:
                information.record_model_thought(event=event, run_id=snapshot.run_id, invocation_id=snapshot.invocation_id,
                    reasoning=text, provider_channel_id=route.channel_id, provider_model_id=route.model_id,
                    host_output_kind="reply", observed_at=FROZEN_AT)
            assert failure.value.code == "HUB-EXPERIENCE-PAYLOAD-TOO-LARGE"
            pending = state.information_control.list_pending_journal()
            assert len(pending) == 1 and pending[0].status == InformationRecordStatus.JOURNAL_PENDING
            assert pending[0].final_information.content[0].data["text"] == text
            m01_bytes = len(_strict_json_bytes(information._append_request(pending[0].final_information).envelope.model_dump(mode="json")))
            assert m01_bytes > LIMIT and journal.repository.high_watermark() == before
            record_property("independent_m01_wrapper_bytes", m01_bytes)
            journal.stop()
            state.stop()
            state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
            journal = _journal(tmp_path / "journal")
            state.start()
            journal.start()
            recovered_information = InformationControlService(state.information_control, journal)
            assert recovered_information.reconcile_pending_journal() == 0
            recovered = state.information_control.query(pending[0].information_id)
            assert recovered.status == InformationRecordStatus.JOURNAL_PENDING
            assert recovered.error_code == "HUB-EXPERIENCE-PAYLOAD-TOO-LARGE"
            assert recovered.final_information.content[0].data["text"] == text
            assert journal.repository.high_watermark() == before
    finally:
        evidence.stop()
        journal.stop()
        state.stop()


def test_maximum_runner_middle_part_failure_restarts_original_invocation_without_model(tmp_path, record_property):
    reasoning = _body((LIMIT - 32768) // 2)
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
    journal = _journal(tmp_path / "journal")
    state.start()
    journal.start()
    runner, gateway, evidence, context, deliveries = _fixture(tmp_path / "runner", text="r7 maximum answer", reasoning=reasoning)
    runner._sessions = state.agent_sessions
    submitted = state.run_repository.register_event(context.root_event, scheduling_key=scheduling_key_for_event(context.root_event), confirmation_policy=SameActorConfirmationPolicy())
    context = replace(context, run_state=state.run_repository.claim_for_execution(submitted.run_id, generation=1, lease_id="r7-maximum-runner-lease").state)
    information = InformationControlService(state.information_control, journal)
    information.prepare_inbound(context.root_event, submitted.run_id)
    runner._thought_recorder = information
    before = journal.repository.high_watermark()
    with journal._database.transaction() as connection:
        connection.execute("CREATE TRIGGER r7_maximum_owned_part_failure BEFORE INSERT ON experience_payload_parts WHEN NEW.part_index=3 BEGIN SELECT RAISE(ABORT,'r7 synthetic middle part interruption'); END")
    second_runner = None
    second_evidence = None
    try:
        failed = runner.process(context)
        assert failed.kind == RunDirectiveKind.FAIL and not deliveries
        session = state.agent_sessions.get(submitted.run_id)
        invocation_id = session.pending.invocation_id
        durable = runner._recorder.load_model_result(run_id=submitted.run_id, invocation_id=invocation_id, event_id=context.root_event.event_id)
        assert durable["status"] == "pending" and "thought" not in durable["completed_children"]
        assert journal.repository.high_watermark() == before
        assert journal._database.read_all("SELECT * FROM experience_payload_parts") == []
        pending = state.information_control.list_pending_journal()
        assert len(pending) == 1 and pending[0].status == InformationRecordStatus.JOURNAL_PENDING
        assert pending[0].final_information.content[0].data["text"] == reasoning
        index = evidence.trace_database.read_one("SELECT terminal_bytes FROM model_result_pending")
        assert LIMIT - 32768 < index["terminal_bytes"] <= LIMIT
        record_property("runner_terminal_bytes", index["terminal_bytes"])
        record_property("runner_m01_bytes", len(_strict_json_bytes(information._append_request(pending[0].final_information).envelope.model_dump(mode="json"))))
        assert state.agent_sessions.mark_cleanup_if_unleased(submitted.run_id) is False
        assert len(gateway.requests) == 1
        with journal._database.transaction() as connection:
            connection.execute("DROP TRIGGER r7_maximum_owned_part_failure")
        runner._capability_executor.stop()
        evidence.stop()
        journal.stop()
        state.stop()
        state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(tmp_path / "state")))
        journal = _journal(tmp_path / "journal")
        state.start()
        journal.start()
        _, recovery_gateway, _, second_runner, registry = build_runtime(tmp_path / "runner", [])
        second_evidence = RuntimeEvidenceService(config=XingshiConfig(data_directory=str(tmp_path / "runner" / "trace")))
        second_evidence.start()
        second_runner._recorder = XingshiRecorder(second_evidence.trace_repository)
        second_runner._durable_results_enabled = True
        second_runner._sessions = state.agent_sessions
        second_runner._prompt_manager.snapshot_repository = second_evidence.prompt_snapshots
        second_runner._thought_recorder = InformationControlService(state.information_control, journal)
        registry.start()
        second_runner._capability_executor.start()
        assert second_runner.process(context).kind == RunDirectiveKind.COMPLETE
        assert recovery_gateway.requests == [] and len(gateway.requests) == 1
        assert len(deliveries) == 1 and deliveries[0][1][0].text == "r7 maximum answer"
        recovered = state.information_control.query(pending[0].information_id)
        assert recovered.status == InformationRecordStatus.JOURNALED and recovered.journal_receipt.sequence == before + 1
        assert journal.repository.high_watermark() == before + 1
        assert second_runner._thought_recorder.reconcile_pending_journal() == 0
        closed = second_runner._recorder.load_model_result(run_id=submitted.run_id, invocation_id=invocation_id, event_id=context.root_event.event_id)
        assert closed["status"] == "completed" and "thought" in closed["completed_children"]
        assert state.information_control.query(pending[0].information_id).final_information.content[0].data["text"] == reasoning
    finally:
        runner._capability_executor.stop()
        evidence.stop()
        if second_runner is not None:
            second_runner._capability_executor.stop()
        if second_evidence is not None:
            second_evidence.stop()
        journal.stop()
        state.stop()


def test_notebook_two_actual_segments_preserve_write_clear_container_chain_and_restart(tmp_path, record_property):
    source = SQLiteNotebookV3Repository(tmp_path / "source.sqlite3")
    source.start()
    ref = ThreadLedgerRef("r7-maximum-owned-notebook", 1)
    target = SQLiteNotebookV3Repository(tmp_path / "restored.sqlite3")
    try:
        source.ensure_thread_container(outbox_id="r7-owned-create", thread_ref=ref, idempotency_key="r7-owned-create", source_run_id="r7-owned-run")
        task = source.create_task(ref, goal="synthetic maximum storage witness", confirmed_evidence=[TAIL])
        source.set_active_note("temporary_memo", content=TAIL, expected_revision=0, modified_by="beichen")
        backup = NotebookIncrementalBackupService(source, tmp_path / "notebook-backups")
        baseline = backup.run()
        assert baseline["status"] == "completed"
        source.update_task(ref, task.ledger_task_id, expected_revision=task.revision, current_activity_and_progress="maximum payload verified locally")
        assert source.clear_tasks_current(ref) == 1
        witness = source.ledger_completion_witness(ref, permitted_source_run_ids=("r7-owned-run",))
        assert witness["successful_write"] and witness["active_task_count"] == 0
        source.begin_closing(ref, expected_revision=witness["container_revision"])
        increment = backup.run()
        assert increment["status"] == "completed" and increment["from_change_seq"] == baseline["to_change_seq"] + 1
        assert increment["segment_path"] != baseline["segment_path"]
        source.stop()
        restore = NotebookIncrementalRestoreService(tmp_path / "notebook-backups")
        receipt = restore.restore(target, mode="empty", expected_chain_sha256=increment["chain_sha256"])
        assert receipt["to_change_seq"] == increment["to_change_seq"]
        assert restore.restore(target, mode="empty", expected_chain_sha256=increment["chain_sha256"]) == receipt
        for _ in range(2):
            target.start()
            assert target.list_tasks(ref) == ()
            container = target.database.read_one("SELECT lifecycle_state,source_run_id FROM thread_ledger_containers WHERE logical_work_thread_id=? AND thread_work_generation=?", (ref.logical_work_thread_id, ref.thread_work_generation))
            assert container["lifecycle_state"] == "closing" and container["source_run_id"] == "r7-owned-run"
            assert any(item.content == TAIL for item in target.read_active_notes())
            changes = target.read_backup_delta(after_change_seq=0, cutoff_change_seq=receipt["to_change_seq"])
            assert len(changes) == receipt["to_change_seq"]
            assert {"create", "update", "delete", "closing"} <= {change["operation"] for change in changes}
            target.stop()
        record_property("notebook_change_seq", receipt["to_change_seq"])
        record_property("notebook_segment_count", 2)
    finally:
        source.stop()
        target.stop()
