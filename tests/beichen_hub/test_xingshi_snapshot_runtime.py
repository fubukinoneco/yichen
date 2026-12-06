import time

import pytest

from core.beichen_hub import (
    BeichenHubRuntime,
    CompositeContextProvider,
    HubResponseKind,
    HubRuntimeConfig,
    JsonPersonaStateStore,
    PromptManager,
    PromptingConfig,
    ResponseTextItem,
    RunContext,
    RunDirective,
    RunDirectiveKind,
    XingshiConfig,
    XingshiGraphService,
)
from core.beichen_hub.runtime_evidence import RuntimeEvidenceService
from core.beichen_hub.contracts import (
    new_invocation_id,
    new_run_id,
    new_snapshot_id,
)
from core.beichen_hub.errors import (
    HUB_PROMPT_SNAPSHOT_SAVE_FAILED,
    HubRuntimeError,
)

from .runtime_factories import message_event


def service_for(tmp_path) -> tuple[RuntimeEvidenceService, XingshiGraphService]:
    config = XingshiConfig(data_directory=str(tmp_path))
    evidence = RuntimeEvidenceService(config=config)
    return evidence, XingshiGraphService(config=config, evidence_service=evidence)


def test_prompt_snapshot_persists_across_service_restart(tmp_path) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    service.start()
    event = message_event("snapshot:persist", text="persistent prompt")
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(()),
        snapshot_repository=service.prompt_snapshots,
    )
    assembly = manager.assemble(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    service.stop()
    evidence.stop()

    restarted_evidence, restarted = service_for(tmp_path)
    restarted_evidence.start()
    restarted.start()
    try:
        restored = restarted.prompt_snapshots.get(
            assembly.snapshot.snapshot_id
        )
        assert restored == assembly.snapshot
        assert restored.context_capture_status == "captured"
        assert restored.context is not None
        assert [item.provider_id for item in restored.context.providers] == ["empty"]
        health = restarted.health()
        assert health["trace"]["row_counts"] == {
            "trace_records": 1,
            "prompt_snapshots": 1,
        }
    finally:
        restarted.stop()
        restarted_evidence.stop()


def test_prompt_snapshot_round_trip_allows_module_end_marker_in_content(
    tmp_path,
) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    service.start()
    try:
        event = message_event("snapshot:embedded-marker", text="hello")
        manager = PromptManager(
            config=PromptingConfig(),
            persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
            context_retriever=CompositeContextProvider(()),
            snapshot_repository=service.prompt_snapshots,
        )
        frozen = manager.freeze(
            root_event=event,
            trigger_event=event,
            run_id=new_run_id(),
            invocation_id=new_invocation_id(),
        )
        snapshot = manager.assemble_frozen(
            frozen,
            persist_snapshot=False,
        ).snapshot
        first = snapshot.modules[0]
        marker = f"\n=== END BEICHEN MODULE: {first.module_id.value} ===\n"
        content = f"{first.rendered_content}{marker}still module content"
        block = manager._module_block(first.module_id, content)
        modules = [
            first.model_copy(
                update={"rendered_content": content, "rendered_block": block}
            ),
            *snapshot.modules[1:],
        ]
        system_prompt = "\n\n".join(module.rendered_block for module in modules)
        system_message = snapshot.messages[0].model_copy(
            update={
                "content": [
                    snapshot.messages[0].content[0].model_copy(
                        update={"text": system_prompt}
                    )
                ]
            }
        )
        modified = snapshot.model_copy(
            update={
                "modules": modules,
                "system_prompt": system_prompt,
                "messages": [system_message, *snapshot.messages[1:]],
            }
        )

        service.prompt_snapshots.save(modified)
        assert service.prompt_snapshots.get(modified.snapshot_id) == modified
    finally:
        service.stop()
        evidence.stop()


def test_prompt_snapshot_reuses_flat_prior_content_and_recovers_cold(
    tmp_path,
) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    service.start()
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(()),
        snapshot_repository=service.prompt_snapshots,
    )
    event = message_event("snapshot:ten-rounds", text="initial message")
    frozen = manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    base = manager.assemble_frozen(frozen, persist_snapshot=False).snapshot
    snapshots = []
    messages = list(base.messages)
    legacy_logical = 0
    legacy_stored = 0
    for index in range(10):
        if index:
            template = base.messages[-1]
            messages.append(
                template.model_copy(
                    update={
                        "role": "assistant",
                        "content": [
                            template.content[0].model_copy(
                                update={"text": f"assistant turn {index}"}
                            )
                        ],
                    }
                )
            )
        messages_hash = manager._hash_messages(messages)
        snapshot = base.model_copy(
            update={
                "snapshot_id": new_snapshot_id(),
                "invocation_id": new_invocation_id(),
                "messages": list(messages),
                "messages_hash": messages_hash,
                "prompt_bundle_hash": messages_hash,
            }
        )
        legacy = service.prompt_snapshots._storage_payload(snapshot)
        legacy_encoded = service.prompt_snapshots._codec.encode(legacy)
        legacy_logical += legacy_encoded.uncompressed_bytes
        legacy_stored += len(legacy_encoded.payload)
        service.prompt_snapshots.save(snapshot)
        snapshots.append(snapshot)

    rows = service.prompt_snapshots._database.read_all(
        "SELECT * FROM prompt_snapshots ORDER BY rowid"
    )
    assert sum(int(row["payload_bytes"]) for row in rows) < legacy_logical
    assert sum(len(bytes(row["payload"])) for row in rows) < legacy_stored
    final_payload = service.prompt_snapshots._codec.decode(
        codec=rows[-1]["payload_codec"],
        payload=bytes(rows[-1]["payload"]),
        sha256=rows[-1]["payload_sha256"],
    )
    assert final_payload["capability_catalog_reference"] == snapshots[0].snapshot_id
    references = [
        item for item in final_payload["message_references"] if item is not None
    ]
    assert references
    assert all(
        item["source_snapshot_id"] != snapshots[-2].snapshot_id
        for item in references[:-1]
    )
    service.stop()
    evidence.stop()

    restarted_evidence, restarted = service_for(tmp_path)
    restarted_evidence.start()
    restarted.start()
    try:
        assert [
            restarted.prompt_snapshots.get(snapshot.snapshot_id)
            for snapshot in snapshots
        ] == snapshots
    finally:
        restarted.stop()
        restarted_evidence.stop()


def test_prompt_snapshot_failed_duplicate_does_not_pollute_reuse_cache(
    tmp_path,
) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    service.start()
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(()),
        snapshot_repository=service.prompt_snapshots,
    )
    event = message_event("snapshot:duplicate", text="initial message")
    frozen = manager.freeze(
        root_event=event,
        trigger_event=event,
        run_id=new_run_id(),
        invocation_id=new_invocation_id(),
    )
    first = manager.assemble_frozen(frozen, persist_snapshot=False).snapshot
    service.prompt_snapshots.save(first)
    template = first.messages[-1]
    appended = [
        *first.messages,
        template.model_copy(
            update={
                "role": "assistant",
                "content": [
                    template.content[0].model_copy(update={"text": "new answer"})
                ],
            }
        ),
    ]
    messages_hash = manager._hash_messages(appended)
    duplicate = first.model_copy(
        update={
            "messages": appended,
            "messages_hash": messages_hash,
            "prompt_bundle_hash": messages_hash,
        }
    )
    with pytest.raises(HubRuntimeError) as captured:
        service.prompt_snapshots.save(duplicate)
    assert captured.value.code == HUB_PROMPT_SNAPSHOT_SAVE_FAILED

    successor = duplicate.model_copy(
        update={
            "snapshot_id": new_snapshot_id(),
            "invocation_id": new_invocation_id(),
        }
    )
    service.prompt_snapshots.save(successor)
    assert service.prompt_snapshots.get(first.snapshot_id) == first
    assert service.prompt_snapshots.get(successor.snapshot_id) == successor
    service.stop()
    evidence.stop()

    restarted_evidence, restarted = service_for(tmp_path)
    restarted_evidence.start()
    restarted.start()
    try:
        assert restarted.prompt_snapshots.get(first.snapshot_id) == first
        assert restarted.prompt_snapshots.get(successor.snapshot_id) == successor
    finally:
        restarted.stop()
        restarted_evidence.stop()


class CompleteProcessor:
    def process(self, context: RunContext) -> RunDirective:
        context.publish(
            HubResponseKind.FINAL,
            [ResponseTextItem(text="done")],
        )
        return RunDirective(kind=RunDirectiveKind.COMPLETE)


def test_runtime_integration_records_input_state_and_response(tmp_path) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
        components=(service,),
        recorder=service.recorder,
    )
    runtime.start()
    try:
        event = message_event("runtime:trace", text="secret-current")
        event = event.model_copy(
            update={"raw_payload": {"api_key": "full-trace-secret"}}
        )
        submission = runtime.submit_event(event)
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            if runtime.get_run(submission.run_id).status.value == "completed":
                break
            time.sleep(0.01)
        else:
            raise AssertionError("run did not complete")

        traces = service.trace_repository.latest_for_run(submission.run_id)
        categories = {trace.category.value for trace in traces}
        assert {"submission", "run_state", "response"} <= categories
        inbound = service.trace_repository.latest_for_event(event.event_id)
        received = next(
            trace for trace in inbound if trace.name == "inbound.event.received"
        )
        assert "raw_payload" not in received.payload
        assert "full-trace-secret" not in str(received.payload)
        assert "full-trace-secret" not in str(service.health())
        assert "secret-current" not in str(runtime.health().component_health)

        assert not (tmp_path / "memory.sqlite3").exists()
    finally:
        runtime.stop()
        evidence.stop()


def test_duplicate_submission_is_traced_without_duplicate_memory(
    tmp_path,
) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    runtime = BeichenHubRuntime(
        processor=CompleteProcessor(),
        config=HubRuntimeConfig(coordinator_interval_seconds=0.005),
        components=(service,),
        recorder=service.recorder,
    )
    runtime.start()
    try:
        event = message_event("runtime:duplicate", text="one memory")
        first = runtime.submit_event(event)
        duplicate = runtime.submit_event(event)

        assert duplicate.duplicate is True
        assert duplicate.run_id == first.run_id
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            if runtime.get_run(first.run_id).status.value == "completed":
                break
            time.sleep(0.01)
        else:
            raise AssertionError("run did not complete")

        traces = service.trace_repository.latest_for_event(event.event_id)
        submissions = [
            trace
            for trace in traces
            if trace.category.value == "submission"
        ]
        assert {trace.payload["duplicate"] for trace in submissions} == {
            False,
            True,
        }
        assert not (tmp_path / "memory.sqlite3").exists()
    finally:
        runtime.stop()
        evidence.stop()


def test_prompt_snapshot_and_trace_roll_back_together(
    tmp_path,
    monkeypatch,
) -> None:
    evidence, service = service_for(tmp_path)
    evidence.start()
    service.start()
    event = message_event("snapshot:atomic")
    manager = PromptManager(
        config=PromptingConfig(),
        persona_store=JsonPersonaStateStore(tmp_path / "persona.json"),
        context_retriever=CompositeContextProvider(()),
        snapshot_repository=service.prompt_snapshots,
    )

    def fail_trace_insert(_connection, _record) -> None:
        raise OSError("trace insert failed")

    monkeypatch.setattr(
        service.trace_repository,
        "insert",
        fail_trace_insert,
    )
    try:
        with pytest.raises(HubRuntimeError) as captured:
            manager.assemble(
                root_event=event,
                trigger_event=event,
                run_id=new_run_id(),
                invocation_id=new_invocation_id(),
            )
        assert captured.value.code == HUB_PROMPT_SNAPSHOT_SAVE_FAILED
        assert service.health()["trace"]["row_counts"] == {
            "trace_records": 0,
            "prompt_snapshots": 0,
        }
    finally:
        service.stop()
        evidence.stop()
