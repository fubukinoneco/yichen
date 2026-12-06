"""0.2.2 internal source admission, never evidence of a packaged update or downgrade."""

from base64 import b64decode
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError, control_drafts, plugin_environment, schedule_control, schedule_dispatch, storage
from core.conversation_framework.attachments import AttachmentError, MAX_READ_BYTES
from core.yichen_llm_workbench.v2.agent_runtime.contracts import StartTurnRequest
from tests.fixtures import rel022_conversation_sources as source
from tools.architecture.check_release_schema_matrix import source_snapshot


ROOT = Path(__file__).resolve().parents[2]
B03 = ROOT / ".validation/b22g2"
A13 = ROOT / ".validation/rel021-export-local-a13/export/tree"
ARCHIVE = ROOT / "work/project-plugin-acceptance/samples/01-project-with-chats.zip"
PINS = {
    B03: (B03 / "build/p3/yichen-release-manifest.json",
          "4843a236d803b0bd1c6584557e6becd4e4fe13b1ac851ced189fa0f967bf9089"),
    A13: (ROOT / "build/s21l11/build/p/yichen-release-manifest.json",
          "f6e6faf5d84f0a8d34173ce43bb11d0cd15aa789a892905a7512b2c2fb41f8ca"),
}
FRAMEWORK = "conversation_framework"
OWNER = source.IDENTITY
METADATA_SCOPE = "registered_owner_metadata_envelopes_only"
SELECTORS = {
    "history-b03": ("s0386", "s0527", "s0599"),
    "history-a13": ("s0386",),
    "history-full-a13": ("s0382", "s0400", "s0601"),
    "draft-published-True": ("s0377", "s0381", "s0408", "s0419", "s0530", "s0535", "s0603", "s0630"),
    "plugin": ("s0631",),
    "schedule": ("s0443", "s0446", "s0492", "s0493"),
    "schedule-a13": ("s0443", "s0446", "s0492", "s0493"),
    "plugin-a13": ("s0631",),
    "local-metadata-a13": ("s0058", "s0559", "s0590"),
    "sequence-a13": ("s0229", "s0485", "s0490"),
    "command-workspace-a13": ("s0385", "s0627", "s0628"),
    "engineering-backup-a13": ("s0405", "s0406", "s0411"),
    "local-channels-a13": ("s0248", "s0577"),
    "beichen-journal-a13": ("s0067",),
    "beichen-runtime-state-a13": ("s0045", "s0046", "s0047"),
    "ocr-content-credentials-a13": ("s0576", "s0579", "s0585", "s0586"),
}


def seed(tmp_path, case, *, exact=B03):
    manifest, pin = PINS[exact]
    if not exact.is_dir() or not manifest.is_file():
        pytest.skip("requires the retained exact release source and manifest")
    if case == "history" and exact == B03:
        if not ARCHIVE.is_file():
            pytest.skip("requires the original 0.2.2 project archive")
        raw = ARCHIVE.read_bytes()
        assert source.sha(raw) == source.ORIGINAL_ARCHIVE
        (tmp_path / "original.zip").write_bytes(raw)
        (tmp_path / "archive-destination").mkdir()
    result = subprocess.run([sys.executable, "-IB", str(Path(source.__file__)), str(exact), str(manifest), pin,
                             str(tmp_path), case], cwd=tmp_path, text=True, encoding="utf-8",
                            capture_output=True, timeout=60)
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def inventory(tmp_path, *relatives):
    root = tmp_path / "data"
    return {file.relative_to(root).as_posix(): file.read_bytes()
            for path in relatives for file in (root / path).rglob("*")
            if file.is_file() and not file.name.endswith(".lock")}


def inspect_exact_old_metadata(tmp_path, expected):
    """Present isolated copies of the original writer's bytes in the installer Data layout."""
    from core.beichen_hub.maintenance_inspect import inspect_data

    install_data = tmp_path / "synthetic-installed-data"
    catalog = install_data / "identities/catalog.json"
    catalog.parent.mkdir(parents=True)
    person = OWNER["owner_person_id"]
    catalog.write_text(json.dumps({"identities": [{"person_id": person}]}), encoding="utf-8")
    owner = install_data / "sidecars/llm-workbench" / person
    for relative in ("conversation_framework/directory.json", "conversation_framework/schedules.json",
                     "conversation_plugins/catalog.json", "conversation_framework/interactive-compaction.v1.json"):
        path = tmp_path / "data" / relative
        if path.is_file():
            copied = owner / relative
            copied.parent.mkdir(parents=True, exist_ok=True)
            copied.write_bytes(path.read_bytes())

    def contents():
        return {path.relative_to(install_data).as_posix(): path.read_bytes()
                for path in install_data.rglob("*") if path.is_file()}

    before = contents()
    report = inspect_data(install_data, local_021_to_022=True)
    assert report["supported"] and contents() == before
    assert report["local_021_to_022"]["scope"] == METADATA_SCOPE
    assert report["local_021_to_022"]["authenticated_owner_readback_performed"] is False
    assert report["local_021_to_022"]["checked_files"] == expected
    return True


def evidence(label, old, **observations):
    directory = os.environ.get("YICHEN_ARTIFACT_EVIDENCE")
    if directory is not None:
        admitted = set(SELECTORS.get(label, ()))
        selected = []
        if admitted:
            catalog = json.loads((ROOT / "architecture/persistent_owner_catalog.json").read_bytes())
            for row in catalog["source_bindings"]:
                if row["source_id"] in admitted:
                    path, selector = row["path"], row["selector"]
                    selected.append({"source_id": row["source_id"], "path": path, "selector": selector,
                                     **source_snapshot(ROOT / path, selector)})
            assert {row["source_id"] for row in selected} == admitted
        with (Path(directory) / f"rel022-conversation-{label}.json").open("x", encoding="utf-8") as file:
            qualification = ("exact_local_0_2_1_source_forward_owner_witness_not_packaged" if label.endswith("-a13")
                             else "internal_fresh_install_source_only")
            json.dump({"kind": "isolated_source_owner_witness", "qualification": qualification,
                       "source": old["source"], "admitted_sources": selected, **observations}, file, indent=2)


def history_file(tmp_path, scope):
    return tmp_path / "data" / FRAMEWORK / "history" / scope["conversation_id"] / "events.jsonl"


@pytest.mark.parametrize("exact", [B03, A13], ids=["b03", "a13"])
def test_exact_old_history_attachment_cold_read_and_new_import(tmp_path, exact):
    old = seed(tmp_path, "history", exact=exact)
    inventory_roots = (FRAMEWORK, "conversation_attachments", "conversation_plugins", "project_directories")
    before = inventory(tmp_path, *inventory_roots)
    target, peer = source.scope(old["target"]), source.scope(old["neighbor"])
    old_file = (tmp_path / "visual.mp4").read_bytes()
    attachment_id = old["attachment"]["id"]
    read = {**target, "attachment_id": attachment_id, "offset": 0}
    with source.opened(tmp_path, identity={**OWNER, "identity_epoch": "cold-epoch"}) as lane:
        live = {row["session"]["conversation_id"]: row for row in lane.cf("session.list")["sessions"]}
        additional = {"can_branch": True} if exact == A13 else {}
        assert live[target["conversation_id"]] == {**old["target"], **additional}
        assert live[peer["conversation_id"]] == {**old["neighbor"], **additional}
        assert lane.call(source.READ, target)["events"] == old["target_history"]
        assert lane.call(source.READ, peer)["events"] == old["peer_history"]
        assert lane.cf("attachment.list", **target)["attachments"] == [old["attachment"]]
        assert not lane.cf("attachment.list", **peer)["attachments"]
        with pytest.raises(FrameworkError, match="attachment_scope_denied"):
            lane.cf("attachment.visual_preview", **{**read, "conversation_id": peer["conversation_id"]})
        with pytest.raises(AttachmentError, match="attachment_unavailable"):
            lane.cf("attachment.visual_preview", **{**peer, "attachment_id": attachment_id, "offset": 0})
        first = lane.cf("attachment.visual_preview", **read)
        second = {**read, "offset": MAX_READ_BYTES}
        with pytest.raises(AttachmentError, match="attachment_changed"):
            lane.cf("attachment.visual_preview", **second, expected_sha256="0" * 64)
        last = lane.cf("attachment.visual_preview", **second, expected_sha256=first["sha256"])
        assert first["sha256"] == last["sha256"] == source.sha(old_file)
        assert b64decode(first["bytes_base64"]) + b64decode(last["bytes_base64"]) == old_file
        if exact == B03:
            imported = old["imported"]
            path = history_file(tmp_path, imported)
            baseline = path.read_bytes()
            raw = json.loads(baseline.splitlines()[-1])["payload"]
            assert raw["final_item_ids"] == [raw["final_item_id"]]
            page = lane.call(source.READ, imported)
            assert [event["payload"]["text"] for event in page["events"][:2]] == [
                "What does the demo script do?", "It prints a fixed marker."]
            last_event = page["events"][-1]
            assert last_event["payload"] == {key: val for key, val in raw.items() if key != "final_item_ids"}
            assert lane.call(source.READ, {**imported, "after_sequence": last_event["sequence"] - 1,
                                          "limit": 1})["events"] == [last_event]
            assert lane.call(source.READ, old["empty"])["events"] == []
        assert not lane.gateway.actions
        assert inventory(tmp_path, *inventory_roots) == before

    if exact == B03:
        # Exercise the logged start and output in the exact imported conversation, not a new one.
        request = StartTurnRequest(**imported, request_id=source.uid(), text="New synthetic question")
        with source.opened(tmp_path) as lane, lane.host.invocation(lane.wire(source.READ, imported)):
            binding = lane.host.issue_binding(**imported)
            fact = {"request_id": request.request_id, "request_sha256": schedule_dispatch._start_digest(request),
                    "action": "start", "disposition": "accepted", "turn_id": source.uid(), "turn_epoch": source.uid()}
            binding.append_event(source.uid(), "turn.command", fact)
            ids = {key: fact[key] for key in ("turn_id", "turn_epoch")}
            for kind, text in (("user_message", request.text), ("assistant_message", "New synthetic answer")):
                final_id = source.uid()
                binding.append_event(source.uid(), "item.completed", {**ids, "item_id": final_id, "text": text,
                    "part_index": 0, "complete": True, "item_type": kind})
            binding.append_event(source.uid(), "turn.state", {**ids, "state": "completed", "final_item_id": final_id})
        with source.opened(tmp_path) as lane:
            extended = lane.call(source.READ, imported)["events"]
            assert extended[:len(page["events"])] == page["events"] and len(extended) == len(page["events"]) + 4
            assert extended[-2]["payload"]["text"] == "New synthetic answer"
            assert extended[-1]["payload"]["final_item_id"] == final_id and path.read_bytes().startswith(baseline)

        # New import is a separate fresh owner and never a surrogate for the old record.
        fresh = tmp_path / "fresh"
        fresh.mkdir()
        (fresh / "original.zip").write_bytes((tmp_path / "original.zip").read_bytes())
        (fresh / "archive-destination").mkdir()
        with source.opened(fresh) as lane:
            base = "project.plugin.archive."
            preview = lane.cf(base + "preview_import")
            assert lane.cf(base + "import", preview_ref=preview["preview_ref"], destination="choose")["status"] == "imported"
            new_scope = source.scope(next(row for row in lane.cf("session.list")["sessions"] if row["title"] == "Synthetic check"))
            raw = json.loads(history_file(fresh, new_scope).read_bytes().splitlines()[-1])["payload"]
            assert "final_item_id" in raw and "final_item_ids" not in raw
        with source.opened(fresh) as lane:
            assert lane.call(source.READ, new_scope)["events"][-1]["payload"] == raw
    evidence("history-b03" if exact == B03 else "history-a13", old, cold_equal_members=len(before),
             attachment_sha256=source.sha(old_file), chunked_copy_exact=True, mismatched_scope_and_digest_denied=True,
             exact_old_singleton_append_cold_and_fresh_new_import=exact == B03)


def test_exact_old_completed_history_reads_then_appends_private_continuation(tmp_path):
    old = seed(tmp_path, "history-full", exact=A13)
    target, peer = source.scope(old["target"]), source.scope(old["neighbor"])
    path, sibling = history_file(tmp_path, target), history_file(tmp_path, peer)
    history_before, sibling_before = path.read_bytes(), sibling.read_bytes()
    request = StartTurnRequest(**target, request_id=source.uid(), text="New synthetic question")
    with source.opened(tmp_path) as lane:
        page = lane.call(source.READ, target)
        assert page["events"] == old["target_history"]
        assert page["events"][-1]["payload"]["final_item_id"] == old["last_final_item_id"]
        assert lane.call(source.READ, peer)["events"] == old["peer_history"]
        assert path.read_bytes() == history_before and sibling.read_bytes() == sibling_before
        with lane.host.invocation(lane.wire(source.READ, target)):
            binding = lane.host.issue_binding(**target)
            turn = {"turn_id": source.uid(), "turn_epoch": source.uid()}
            binding.append_event(source.uid(), "turn.command", {**turn, "request_id": request.request_id,
                "request_sha256": schedule_dispatch._start_digest(request), "action": "start", "disposition": "accepted"})
            binding.append_event(source.uid(), "item.completed", {**turn, "item_id": source.uid(), "item_type": "assistant_message",
                "text": "Synthetic partial answer", "channel": "partial_answer", "part_index": 0, "complete": False})
            binding.append_event(source.uid(), "turn.state", {**turn, "state": "failed", "continuable": True,
                "code": "llm.interactive.response_incomplete", "_continuation_prompt": "Synthetic private prompt",
                "_continuation_reply_errors": []})
    with source.opened(tmp_path) as lane:
        page = lane.call(source.READ, target)
        assert page["events"][:len(old["target_history"])] == old["target_history"]
        assert page["can_continue"] and len(page["events"]) == len(old["target_history"]) + 3
        assert "Synthetic private prompt" not in repr(page) and "_continuation_" not in repr(page)
        with lane.host.invocation(lane.wire(source.READ, target)):
            assert lane.host.issue_binding(**target).read_continuation()["prompt"] == "Synthetic private prompt"
        assert lane.call(source.READ, peer)["events"] == old["peer_history"]
    assert path.read_bytes().startswith(history_before) and sibling.read_bytes() == sibling_before
    evidence("history-full-a13", old, original_completed_turn_unchanged=True,
             old_history_prefix_sha256=source.sha(history_before), sibling_sha256=source.sha(sibling_before),
             new_partial_appended_and_cold_read=True, private_continuation_not_in_public_projection=True)


@pytest.mark.parametrize("published", [False, True], ids=["before-replace", "after-replace"])
def test_old_sessions_draft_unknown_write_and_interrupted_delete(tmp_path, monkeypatch, published):
    old = seed(tmp_path, "draft")
    target, peer = source.scope(old["target"]), source.scope(old["neighbor"])
    history_before = history_file(tmp_path, target).read_bytes()
    peer_before = history_file(tmp_path, peer).read_bytes()
    path = tmp_path / "data" / FRAMEWORK / "composer-drafts-v1.json"
    operation = source.uid()
    gateway = source.Gateway(tmp_path)
    gateway.browser.update([target["conversation_id"], peer["conversation_id"]])

    def row(lane, key):
        with lane.host.invocation(lane.wire(source.READ, {})), lane.host._guard:
            return lane.host._session(lane.host._actor(), **key, right="send")[1]

    def read(drafts, session):
        return drafts.apply(session, "draft_read", None, include_text=True)

    with source.opened(tmp_path, gateway=gateway) as lane:
        store = lane.host.control_drafts
        first, second = row(lane, target), row(lane, peer)
        assert not read(store, first)["has_text"] and not path.exists()
        assert store.apply(first, "draft_edit", source.uid(), expected_revision=0, text="Unsent A")["revision"] == 1
        assert store.apply(second, "draft_edit", source.uid(), expected_revision=0, text="Same title B")["revision"] == 1
        write = control_drafts._atomic_write_bytes

        def lose_receipt(*args, **kwargs):
            if published:
                write(*args, **kwargs)
            raise OSError("fixture publication not acknowledged")

        with monkeypatch.context() as fault:
            fault.setattr(control_drafts, "_atomic_write_bytes", lose_receipt)
            with pytest.raises(FrameworkError, match="storage_result_unknown"):
                store.prepare_send(first, operation, 1)
        with pytest.raises(FrameworkError, match="storage_result_unknown"):
            store.prepare_send(first, operation, 1)
    assert history_file(tmp_path, target).read_bytes() == history_before

    delete = {**target, "mutation_id": source.uid(), "expected_revision": old["target"]["revision"],
              "expected_owner_epoch": old["target"]["owner_epoch"]}
    lookup = {"operation": "session.delete", "request": delete}
    with source.opened(tmp_path, gateway=gateway) as lane:
        store = lane.host.control_drafts
        first, second = row(lane, target), row(lane, peer)
        assert read(store, first)["text"] == "Unsent A"
        assert read(store, second)["text"] == "Same title B"
        assert bool(store.observe_send(first, operation)) == published
        assert store.observe_send(second, operation) is None
        if published:
            with pytest.raises(FrameworkError, match="draft_send_unconfirmed"):
                store.prepare_send(first, source.uid(), 1)
        gateway.refuse_cleanup = True
        with pytest.raises(FrameworkError, match="deletion_result_unknown"):
            lane.cf("session.delete", **delete)
        assert lane.cf("mutation.receipt", **lookup) == {"status": "unknown"}
        assert history_file(tmp_path, target).read_bytes() == history_before
    gateway.refuse_cleanup = False
    with source.opened(tmp_path, gateway=gateway) as lane:
        assert lane.cf("mutation.receipt", **lookup) == {"status": "unknown"}
        commit = storage._atomic_write_bytes

        def lose_delete_receipt(*args, **kwargs):
            assert kwargs["stage"] == "conversation.framework.directory"
            if published:
                commit(*args, **kwargs)
            raise OSError("fixture final deletion catalog publication not acknowledged")

        with monkeypatch.context() as fault:
            fault.setattr(storage, "_atomic_write_bytes", lose_delete_receipt)
            with pytest.raises(FrameworkError, match="deletion_result_unknown"):
                lane.cf("session.list")
    with source.opened(tmp_path, gateway=gateway) as lane:
        prior = {"status": "committed", **target} if published else {"status": "unknown"}
        assert lane.cf("mutation.receipt", **lookup) == prior
        rows = lane.cf("session.list")["sessions"]
        assert rows == [old["neighbor"]]
        assert lane.cf("mutation.receipt", **lookup) == {"status": "committed", **target}
        assert lane.cf("session.delete", **delete)["session"]["state"] == "closed"
        assert list(json.loads(path.read_bytes())["drafts"].values())[0]["text"] == "Same title B"
        assert len(json.loads(path.read_bytes())["drafts"]) == 1
    with source.opened(tmp_path, gateway=gateway) as lane:
        assert lane.cf("session.list")["sessions"] == [old["neighbor"]]
        assert lane.cf("mutation.receipt", **lookup) == {"status": "committed", **target}
        assert read(lane.host.control_drafts, row(lane, peer))["text"] == "Same title B"
        assert gateway.closes == [target["conversation_id"]] and gateway.browser == {peer["conversation_id"]}
    assert not history_file(tmp_path, target).exists()
    assert history_file(tmp_path, peer).read_bytes() == peer_before
    evidence(f"draft-published-{published}", old, unknown_before_or_after_publication=True,
             pending_survived=published, no_history_append=True, delete_reconciled_once=True,
             final_delete_publish_uncertain=True, same_title_neighbor_sha256=source.sha(peer_before))


@pytest.mark.parametrize("exact", [B03, A13], ids=["b03", "a13"])
def test_old_plugin_notes_reopen_revoke_without_execution_or_grant(tmp_path, monkeypatch, exact):
    old = seed(tmp_path, "plugin", exact=exact)
    if exact == A13:
        inspect_exact_old_metadata(tmp_path, {"directory": 1, "schedules": 0, "plugin_catalog": 1, "compaction": 0})
    settings = tmp_path / "data" / FRAMEWORK / "plugin-environments.v1.json"
    unchanged = inventory(tmp_path, FRAMEWORK, "conversation_plugins", "project_directories")
    boundary = old["plugin"]
    catalog = {**old["catalog"], "can_create_generic": True} if exact == A13 else old["catalog"]

    def update(lane, state, action):
        return lane.cf("plugin.environment.update", **boundary, expected_token=state["token"], action=action)

    with source.opened(tmp_path) as lane:
        assert lane.cf("plugin.list") == catalog
        first = lane.cf("plugin.environment.get", **boundary)
        assert first["proposal"] == source.PROPOSAL and first["review"] == "pending"
        assert first["execution"] == "no_qualified_plugin_runner" and first["mode"] == "sandbox_only"
        assert not settings.exists()
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            with lane.host.invocation(lane.wire(plugin_environment.UPDATE, {}), _control_only=True):
                pytest.fail("control must not expose local environment settings")
        with pytest.raises(FrameworkError, match="plugin_access_denied"):
            update(lane, first, "noted")
        mode = update(lane, first, "sandbox_with_host_review")
        saved = update(lane, mode, "noted")
        assert saved["review"] == "noted" and saved["execution"] == first["execution"]
        assert not lane.gateway.actions
    with source.opened(tmp_path, identity={**OWNER, "identity_epoch": "cold-plugin-epoch"}) as lane:
        assert lane.cf("plugin.environment.get", **boundary) == saved
        write = plugin_environment._write_pinned_regular_file

        def lose_receipt(*args, **kwargs):
            write(*args, **kwargs)
            raise OSError("fixture lost answer after publication")

        with monkeypatch.context() as fault:
            fault.setattr(plugin_environment, "_write_pinned_regular_file", lose_receipt)
            with pytest.raises(FrameworkError, match="plugin_result_unknown"):
                update(lane, saved, "sandbox_only")
    with source.opened(tmp_path) as lane:
        rejected_old = lane.cf("plugin.environment.get", **boundary)
        assert rejected_old["mode"] == "sandbox_only" and rejected_old["review"] == "pending"
        assert rejected_old["execution"] == "no_qualified_plugin_runner"
        with pytest.raises(FrameworkError, match="plugin_revision_conflict"):
            update(lane, saved, "noted")
        page = lane.cf("plugin.page", **boundary)["content"]
        assert "Owner note" in page and "DO_NOT_EXPOSE" not in page
        assert lane.cf("plugin.list") == catalog
        assert not lane.gateway.actions
    with source.opened(tmp_path, identity={**OWNER, "workspace_id": "other-workspace"}) as lane:
        with pytest.raises(FrameworkError, match="plugin_workspace_denied"):
            lane.cf("plugin.environment.get", **boundary)
    after = inventory(tmp_path, FRAMEWORK, "conversation_plugins", "project_directories")
    assert after.pop(f"{FRAMEWORK}/{settings.name}") and after == unchanged
    evidence("plugin-a13" if exact == A13 else "plugin", old, only_new_preference_leaf_written=True, old_plugin_catalog_unchanged=True,
             reviewed_never_grants=True, cold_revoke_and_unknown_reply_reconciled=True, alternate_workspace_denied=True,
             exact_old_metadata_inspection_inert=exact == A13,
             installer_metadata_scope=METADATA_SCOPE if exact == A13 else None)


@pytest.mark.parametrize("exact", [B03, A13], ids=["b03", "a13"])
def test_old_schedule_plan_receipts_cold_and_unknown_submission_reconcile(tmp_path, monkeypatch, exact):
    old = seed(tmp_path, "schedule", exact=exact)
    if exact == A13:
        inspect_exact_old_metadata(tmp_path, {"directory": 1, "schedules": 1, "plugin_catalog": 0, "compaction": 0})
    target, peer = source.scope(old["target"]), source.scope(old["neighbor"])
    state = tmp_path / "data" / FRAMEWORK / "schedules.json"
    before = state.read_bytes()
    history_before = history_file(tmp_path, target).read_bytes()
    peer_before = history_file(tmp_path, peer).read_bytes()
    clock = [source.NOW + 1001]
    monkeypatch.setattr(schedule_control, "time_ns", lambda: clock[0] * 1_000_000)
    monkeypatch.setattr(schedule_dispatch, "_now_ms", lambda: clock[0])
    recurring, unknown = (old[key]["schedule_id"] for key in ("plan", "unknown"))
    runner = source.Admission()
    with source.opened(tmp_path) as lane:
        rows = {row["schedule_id"]: row for row in lane.cf("schedule.list")["schedules"]}
        for schedule_id, raw in old["occurrences"].items():
            occurrence = rows[schedule_id]["latest_occurrence"]
            assert occurrence["occurrence_id"] == raw["occurrence_id"] and occurrence["outcome"] == raw["outcome"]
            assert occurrence["receipt"] == raw["receipt"]
        assert rows[recurring]["next_due_unix_ms"] == source.NOW + 60_000
        assert rows[recurring]["latest_occurrence"]["due_unix_ms"] == source.NOW
        assert rows[unknown]["next_due_unix_ms"] is None and state.read_bytes() == before
        assert source.poll(lane, runner) == {"status": "polled", "claimed": 0, "reconciled": 1}
        reconciled = lane.cf("schedule.get", schedule_id=unknown)["schedule"]["latest_occurrence"]
        assert reconciled["occurrence_id"] == old["occurrences"][unknown]["occurrence_id"]
        assert reconciled["outcome"] == "completed" and reconciled["receipt"]["conversation_id"] == target["conversation_id"]
        assert not runner.calls and history_file(tmp_path, target).read_bytes() == history_before
        clock[0] = source.NOW + 60_000
        assert source.poll(lane, runner)["claimed"] == 1
        assert source.poll(lane, runner)["reconciled"] == 1
        [call] = runner.calls
        assert call.conversation_id == target["conversation_id"] and call.project_id == target["project_id"]
        current = lane.cf("schedule.get", schedule_id=recurring)["schedule"]
        assert current["next_due_unix_ms"] == source.NOW + 120_000
        assert current["latest_occurrence"]["due_unix_ms"] == source.NOW + 60_000
        assert current["latest_occurrence"]["outcome"] == "completed"

        with lane.host.invocation(lane.wire(source.READ, target)):
            binding = lane.host.issue_binding(**target)
            other = lane.host.issue_binding(**peer)
            operation = uuid4().hex
            args = {"definition": {"title": "Save-relative", "prompt": "Later", "missed_policy": "latest",
                "target": {"kind": "existing_conversation", **target}, "timing": {"kind": "after", "delay_seconds": 60}}}

            def model(link, action, arguments):
                return lane.host._schedule_control.model_control(action, arguments, actor=lane.host._actor(),
                    binding=link, fresh=lambda: True, operation_id=operation)

            with pytest.raises(FrameworkError, match="schedule_source_denied"):
                model(other, "schedule_create", args)
            relative = model(binding, "schedule_create", args)["result"]
            assert relative["next_due_unix_ms"] == clock[0] + 60_000
            assert model(other, "schedule_receipt", {"operation_id": operation}) == {"receipt": None}
    with source.opened(tmp_path) as lane:
        assert lane.cf("schedule.get", schedule_id=recurring)["schedule"] == current
        assert lane.cf("schedule.get", schedule_id=unknown)["schedule"]["latest_occurrence"] == reconciled
        assert source.poll(lane, runner)["claimed"] == 0 and len(runner.calls) == 1
        with lane.host.invocation(lane.wire(source.READ, target)):
            binding = lane.host.issue_binding(**target)
            result = lane.host._schedule_control.model_control("schedule_create", args,
                actor=lane.host._actor(), binding=binding, fresh=lambda: True, operation_id=operation)
            assert result["result"] == relative
    assert history_file(tmp_path, target).read_bytes().startswith(history_before)
    assert history_file(tmp_path, peer).read_bytes() == peer_before
    evidence("schedule-a13" if exact == A13 else "schedule", old, cold_schedule_bytes_sha256=source.sha(before), latest_result_distinct_from_next_due=True,
             old_unknown_closed_without_launch=True, appended_once_at_next_due=True, model_sibling_denied=True,
             model_due_pinned_at_successful_commit=True, exact_old_metadata_inspection_inert=exact == A13,
             installer_metadata_scope=METADATA_SCOPE if exact == A13 else None)


def test_exact_old_project_grants_hub_and_interactive_preferences_are_inert_then_forward(tmp_path):
    from core.beichen_hub.application import RuntimeHubSettingsStore
    from core.beichen_hub.agent import AgentConfig
    from core.beichen_hub.responsibility import ResponsibilityConfig
    from core.yichen_llm_workbench.v2.agent_runtime.context import DEFAULT_INTERACTIVE_OUTPUT_TOKENS

    old = seed(tmp_path, "local-metadata", exact=A13)
    inspect_exact_old_metadata(tmp_path, {"directory": 1, "schedules": 0, "plugin_catalog": 0, "compaction": 1})
    owned_roots = (FRAMEWORK, "project_directories")
    before = inventory(tmp_path, *owned_roots)
    original = tmp_path / "original-project" / "notes.txt"
    original_bytes = original.read_bytes()
    hub_path = tmp_path / "hub-settings" / "hub_settings.json"
    hub_before = hub_path.read_bytes()
    project = old["project"]
    old_scope = source.scope(old["project_session"])
    grant = project["directories"][0]["grant_ref"]
    with source.opened(tmp_path) as lane:
        [readback] = lane.cf("project.list")["projects"]
        assert {key: readback[key] for key in project if key != "capabilities"} == {
            key: value for key, value in project.items() if key != "capabilities"}
        assert all(readback["capabilities"].get(key) == value for key, value in project["capabilities"].items())
        read_session = next(row for row in lane.cf("session.list")["sessions"] if source.scope(row) == old_scope)
        assert read_session == {**old["project_session"], "can_branch": True}
        assert lane.cf("mutation.receipt", operation="project.create", request=old["receipt_request"]) == old["project_receipt"]
        with lane.host.invocation(lane.wire(source.READ, old_scope)):
            assert lane.host.directory_authority.resolve_grant(lane.host._actor(), grant) == original.parent
            persisted = lane.host._catalog.state.projects[project["project_id"]]
            assert persisted.project_plugin is None and persisted.project_plugin_pending is None
        assert lane.cf("sequence.preferences.get") == old["sequence"]
        expected = {**old["compaction"], "max_output_tokens": DEFAULT_INTERACTIVE_OUTPUT_TOKENS}
        assert lane.cf("compaction.preferences.get") == expected
        assert lane.cf("compaction.preferences.set", expected_revision=expected["revision"],
                       retain_percent=expected["retain_percent"]) == expected
        assert not lane.gateway.actions and inventory(tmp_path, *owned_roots) == before
        new_preference = lane.cf("compaction.preferences.set", expected_revision=expected["revision"],
                                 retain_percent=expected["retain_percent"], max_output_tokens=8_000)

    with source.opened(tmp_path) as lane:
        assert lane.cf("sequence.preferences.get") == old["sequence"] == {"enabled": False, "revision": 1}
        assert lane.cf("compaction.preferences.get") == new_preference
        with pytest.raises(FrameworkError, match="compaction_preference_conflict"):
            lane.cf("compaction.preferences.set", retain_percent=30, expected_revision=0)
        assert lane.cf("mutation.receipt", operation="project.create", request=old["receipt_request"]) == old["project_receipt"]
    after = inventory(tmp_path, *owned_roots)
    assert after.pop(f"{FRAMEWORK}/interactive-compaction.v1.json") != before.pop(f"{FRAMEWORK}/interactive-compaction.v1.json")
    assert after == before and original.read_bytes() == original_bytes

    base = {"agent_base": AgentConfig(), "responsibility_base": ResponsibilityConfig()}
    store = RuntimeHubSettingsStore(hub_path)
    data = store.load_module01_runtime(**base).model_dump(mode="json")
    assert data == {**old["hub"], "agent": {**old["hub"]["agent"], "max_model_output_tokens": DEFAULT_INTERACTIVE_OUTPUT_TOKENS}}
    assert hub_path.read_bytes() == hub_before
    changed = store.update_module01_runtime(expected_revision=data["revision"],
        agent_updates={"max_model_output_tokens": 8_000}, responsibility_updates={}, **base)
    del store
    persisted = RuntimeHubSettingsStore(hub_path).load_module01_runtime(**base)
    assert persisted == changed
    assert persisted.responsibility.model_dump(mode="json") == data["responsibility"]
    assert persisted.agent.model_dump(mode="json") == {**data["agent"], "max_model_output_tokens": 8_000}
    evidence("local-metadata-a13", old, old_project_grant_and_receipt_preserved=True,
             old_directory_material_sha256=source.sha(original_bytes), no_project_plugin_auto_admitted=True,
             old_preference_read_and_noop_unchanged=True, old_sequence_off_preserved=True,
             new_nondefault_interactive_output_cold_read=True, old_hub_settings_sha256=source.sha(hub_before),
             new_nondefault_hub_output_cold_read=True, exact_old_metadata_inspection_inert=True,
             installer_metadata_scope=METADATA_SCOPE)


def test_exact_old_engineering_backup_cold_read_and_new_scoped_edit(tmp_path):
    old = seed(tmp_path, "engineering-backup", exact=A13)
    target, peer = old["engineering"], source.scope(old["neighbor"])
    ref = old["engineering_old_ref"]
    backups = "conversation_engineering_backups"
    before = inventory(tmp_path, backups)
    [original] = old["engineering_old_list"]["backups"]
    assert original["original_sha256"] == source.sha(source.ENGINEERING_ORIGINAL)
    assert set(Path(name).suffix for name in before) == {".bin", ".json"} and len(before) == 2
    history = history_file(tmp_path, target)
    original_history = history.read_bytes()
    path = tmp_path / "original-project" / "notes.txt"
    edited = source.ENGINEERING_OLD_EDIT.encode()

    with source.opened(tmp_path, engineering=True, identity={**OWNER, "identity_epoch": "current-engineering"}) as lane:
        assert lane.cf("engineering.backups.list", **target) == old["engineering_old_list"]
        assert not lane.cf("engineering.backups.list", **peer)["backups"]
        with pytest.raises(FrameworkError, match="engineering_backup_unavailable"):
            lane.cf("engineering.backup.export", **peer, backup_ref=ref, request_id=source.uid())
        assert not lane.gateway.exported
        request = source.uid()
        report = lane.cf("engineering.backup.export", **target, backup_ref=ref, request_id=request)
        assert report == {"request_id": request, "status": "saved", "display_name": "copy.txt",
                          "size_bytes": len(source.ENGINEERING_ORIGINAL)}
        assert lane.gateway.exported == [source.ENGINEERING_ORIGINAL]
        assert history.read_bytes() == original_history and path.read_bytes() == edited
        assert inventory(tmp_path, backups) == before

        changed = source.engineering_edit(lane, target, previous=edited, proposed="Explicit new fixture edit.\n")
        new_ref = changed["backup_ref"]
        assert new_ref != ref and path.read_bytes() == b"Explicit new fixture edit.\n"

    with source.opened(tmp_path, engineering=True, identity={**OWNER, "identity_epoch": "new-engineering-cold"}) as lane:
        states = {row["backup_ref"]: row for row in lane.cf("engineering.backups.list", **target)["backups"]}
        assert states[ref] == original and states[new_ref]["original_sha256"] == source.sha(edited)
        assert not lane.gateway.exported
    after = inventory(tmp_path, backups)
    assert history.read_bytes().startswith(original_history)
    assert len(after) == 4 and {key: after[key] for key in before} == before
    evidence("engineering-backup-a13", old, original_owner_backup_and_authority_cold_read=True,
             original_backup_sha256=original["original_sha256"], original_backup_receipt_and_bytes_unchanged=True,
             export_harness_received_only_authorized_original=True, original_edit_not_replayed=True,
             unexpected_conversation_denied=True, explicit_new_edit_and_backup_cold_read=True,
             actual_save_picker_opened=False, model_or_command_started=False)


def test_exact_old_local_model_catalog_and_search_policy_forward_read(tmp_path):
    from core.llm_core.config_store import ConfigStore, ConfigStoreError
    from core.llm_core.search_channels import BeichenSearchChannels, SearchChannelError

    old = seed(tmp_path, "local-channels", exact=A13)
    expected = old["local_channels"]
    store = ConfigStore(tmp_path / "channel-config")
    path = tmp_path / "search" / "search_channels.json"
    before = {file: file.read_bytes() for file in (store.channels_path, path)}

    def no_search(*args, **kwargs):
        pytest.fail("compatibility read must not call a provider")

    search = BeichenSearchChannels(path, search_provider=no_search)
    assert search.snapshot() == expected["search"]
    assert not search.snapshot()["credential_present"]
    assert BeichenSearchChannels(tmp_path / "other-search" / path.name).snapshot()["revision"] == 0
    stored = store.load_registered_channels()
    assert stored.model_dump(mode="json") == expected["catalog"]
    with source.local_speech_manager(tmp_path, store) as manager:
        assert [list(key) for key in manager.capture_routes()._routes] == expected["routes"]
        stt = manager.catalog_adapter("local_stt").speech
        tts = manager.catalog_adapter("local_tts").speech
        assert (stt._num_threads, tts._num_threads) == (2, 3)
        assert stt._model_root == tmp_path / "explicit-speech-models"
        assert tts._model_root == tmp_path / "model-bank/models"
        assert stt._recognizer is None and tts._tts is None
    assert all(file.read_bytes() == raw for file, raw in before.items())

    first, sibling = stored.channels
    disabled = first.model_copy(update={"enabled": False})
    with pytest.raises(ConfigStoreError, match="revision changed"):
        store.update_channel(first.channel_id, disabled, expected_revision=stored.catalog_revision - 1)
    latest = store.update_channel(first.channel_id, disabled, expected_revision=stored.catalog_revision)
    assert latest.channels == [disabled, sibling]
    assert latest.channel_authority_generations[first.channel_id] == stored.channel_authority_generations[first.channel_id] + 1

    changed_search = search.apply({"expected_revision": expected["search"]["revision"], "mutation_kind": "update_channel",
        "channel_id": "local_no_api", "enabled": True, "default_limit": 9, "request_timeout_seconds": 14.0})
    assert changed_search["primary"] == expected["search"]["primary"]
    assert changed_search["default_limit"] == 9 and changed_search["schema_version"] == "2.0"
    cold_search = BeichenSearchChannels(path, search_provider=no_search)
    assert cold_search.snapshot() == changed_search
    with pytest.raises(SearchChannelError) as conflict:
        cold_search.apply({"expected_revision": 0, "mutation_kind": "replace_policy"})
    assert conflict.value.code == "hub.search.revision_conflict"
    with source.local_speech_manager(tmp_path, ConfigStore(store.config_dir)) as manager:
        assert manager.capture_routes().revision == latest.catalog_revision
        assert manager.catalog_adapter("local_stt") is None and manager.catalog_adapter("local_tts") is not None
    assert not (tmp_path / "model-bank").exists() and not (tmp_path / "other-search").exists()
    evidence("local-channels-a13", old, original_local_model_ids_and_options_cold_read=True,
             legacy_explicit_speech_model_root_preserved=True, managed_implicit_speech_path_uses_current_detached_root=True,
             original_model_catalog_sha256=source.sha(before[store.channels_path]),
             original_search_v1_sha256=source.sha(before[path]), reads_did_not_write=True,
             explicit_revocation_and_search_v2_cold_read=True, credentials_or_providers_used=False)


def test_exact_old_beichen_invocation_journal_cold_start_retains_only_original_facts(tmp_path):
    from core.beichen_hub.sequence_protocol.dispatcher import ProtocolNodeDispatcher
    from core.beichen_hub.sequence_protocol.invocation_journal import ProtocolInvocationPin, SQLiteProtocolInvocationJournal
    from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
    from core.beichen_hub.sequence_protocol.runtime import ProtocolRuntime
    from core.beichen_hub.sequence_protocol.script_manifest import TrustedScriptManifest

    old = seed(tmp_path, "beichen-journal", exact=A13)
    found = old["invocation_journal"]
    path = tmp_path / source.BEICHEN_JOURNAL
    before = path.read_bytes()
    journal = SQLiteProtocolInvocationJournal(path)
    for status, invocation in found["roles"].items():
        assert journal.read_status(invocation) == status
        assert journal.read(invocation) == found["records"][status]
    assert path.read_bytes() == before

    def create_runtime(owner):
        return ProtocolRuntime(registry=AbilityProtocolRegistry(), invocation_journal=owner,
            trusted_script_manifest=TrustedScriptManifest(), node_dispatcher=ProtocolNodeDispatcher())

    runtime = create_runtime(journal)
    runtime.start()
    try:
        health = runtime.health()
        assert health["run_count"] == 0 and health["invocation_journal"] == {"kind": "sqlite", "records": 3, "recovery_blocked": 1}
        for status in ("completed", "awaiting_child"):
            assert journal.read(found["roles"][status]) == found["records"][status]
        running = found["roles"]["running"]
        blocked = journal.read(running)
        assert blocked["status"] == "recovery_blocked" and blocked["finished_at"] is not None
        assert {**blocked, "status": "running", "finished_at": None} == found["records"]["running"]
        waiting = found["roles"]["awaiting_child"]
        assert journal.checkpoint(waiting) == journal.continuation_proof(waiting) == found["checkpoint"]
        with pytest.raises(ValueError, match="no resumable child checkpoint"):
            journal.checkpoint(running)

        fresh = "inv_" + "4" * 32
        journal.begin(ProtocolInvocationPin(fresh, "synthetic.new-journal-owner", "1.0.0", {"kind": "fixture"}))
        journal.finish(fresh, status="completed", output_hash="e" * 64)
    finally:
        runtime.stop()

    cold = SQLiteProtocolInvocationJournal(path)
    runtime = create_runtime(cold)
    runtime.start()
    try:
        assert cold.read(fresh)["output_hash"] == "e" * 64
        assert cold.read(running) == blocked and cold.checkpoint(waiting) == found["checkpoint"]
        assert cold.read(found["roles"]["completed"]) == found["records"]["completed"]
        assert runtime.health()["run_count"] == 0
    finally:
        runtime.stop()
    evidence("beichen-journal-a13", old, original_sqlite_sha256=source.sha(before),
             readonly_status_and_completed_facts_preserved=True, awaiting_child_proof_retained_not_resumed=True,
             only_unfinished_running_state_marked_recovery_blocked=True, startup_did_not_dispatch=True,
             explicit_new_row_read_after_second_cold_start=True, full_beichen_host_started=False)


def test_exact_old_sequence_access_and_skill_head_forward_cold_read(tmp_path):
    from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GROUP, WORKBENCH_SCHEDULE_GROUP
    from core.beichen_hub.capabilities.tool_package_author import REVISION_CONFLICT
    from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
    from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
    from core.beichen_hub.errors import HubRuntimeError
    from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
    from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill

    old = seed(tmp_path, "sequence-owners", exact=A13)
    sequence = tmp_path / "sequence"
    access_db = sequence / "state/runtime_state.sqlite3"
    access_before = access_db.read_bytes()
    with source.sequence_owners(sequence) as (access, broker, monitor):
        target = CallerAccessTarget(kind="tool_group", id=WORKBENCH_CONTROL_GROUP)
        assert not access.inspect(target).flags.workbench
        assert source.sequence_control(broker, "conversation") == {"state": "unavailable"}
        assert source.sequence_control(broker, "schedule") == {"state": "unavailable"}
        assert access.visibility_revision() == old["old_schedule_receipt"]["revision"] == 1
        assert source.sequence_control(broker, "conversation", {**OWNER, "owner_person_id": "different-owner"}) == {"state": "unavailable"}
        assert old["old_monitor"] in source.sequence_snapshots(monitor, WORKBENCH_SCHEDULE_GROUP)
        assert source.sequence_observation(broker, WORKBENCH_SCHEDULE_GROUP, "interactive-old-pending", "terminal", outcome="succeeded") == {"state": "unavailable"}
    assert access_db.read_bytes() == access_before

    with source.sequence_owners(sequence) as (access, broker, monitor):
        restored = source.sequence_edit(access, "new-explicit-on", WORKBENCH_CONTROL_GROUP, True)
        revision = restored["revision"]
        assert revision == 2 and restored["changed"]
        assert source.sequence_control(broker, "conversation") == {"state": "current", "revision": revision}
        assert source.sequence_control(broker, "schedule") == {"state": "unavailable"}
    with source.sequence_owners(sequence) as (access, broker, monitor):
        assert source.sequence_control(broker, "conversation") == {"state": "current", "revision": revision}
        assert old["old_monitor"] in source.sequence_snapshots(monitor, WORKBENCH_SCHEDULE_GROUP)

    skill = tmp_path / "skill"
    db = skill / "tool-author/registrations.sqlite3"
    db_before = db.read_bytes()
    original = old["skill_head"]
    with source.skill_author(skill) as (author, context):
        head = author.read_current_owned_head(original["package_id"], ToolBindingKind.SKILL)
        assert head is not None and head.revision == 1
        assert head.candidate_id == original["candidate_id"]
        assert head.definition.model_dump(mode="json") == original["definition"]
        assert head.manifest.model_dump(mode="json") == original["manifest"]
        assert head.accepted.model_dump(mode="json") == original["accepted"]
        assert {path: source.sha(raw) for path, raw in head.materials.items()} == original["materials"]
        assert read_owned_standard_skill(head.definition, head.materials).resource("references/note.md") == b"Original material.\n"
        assert db.read_bytes() == db_before
        rows = author._read("SELECT action, result_json FROM operations WHERE operation_id=?", ("register-skill-old",))
        [previous_receipt] = rows
        previous = json.loads(previous_receipt[1])
        assert previous_receipt[0] == "register"
        assert previous["_effect_receipt"] == old["skill_receipt"]["_effect_receipt"]
        new, definition = source.skill_candidate(author, context, "new", body="Read the updated instructions without execution.")
        assert definition.package_id == original["package_id"] and new["candidate_id"] != head.candidate_id
        with pytest.raises(HubRuntimeError) as error:
            author.register(new["candidate_id"], None, context("register-stale-new"))
        assert error.value.code == REVISION_CONFLICT
        assert author.registered_candidate(original["package_id"]) == head.candidate_id
        receipt = author.register(new["candidate_id"], 1, context("register-skill-new"))
        assert receipt["revision"] == 2

    with source.skill_author(skill) as (author, _):
        head = author.read_current_owned_head(original["package_id"], ToolBindingKind.SKILL)
        assert head.revision == 2 and head.candidate_id == new["candidate_id"]
        assert author._read("SELECT action, result_json FROM operations WHERE operation_id=?", ("register-skill-old",)) == rows
        definition, manifest, files = load_tool_candidate(author.store, original["candidate_id"])
        assert definition.model_dump(mode="json") == original["definition"]
        assert manifest.model_dump(mode="json") == original["manifest"]
        assert {path: source.sha(raw) for path, raw in files.items()} == original["materials"]

    evidence("sequence-a13", old, explicit_old_off_preserved_without_new_authority=True,
             cold_access_db_sha256=source.sha(access_before), previous_monitor_terminal_remains=True,
             old_pending_not_admitted_as_terminal=True, new_explicit_on_cold=True,
             old_skill_exact_head_receipt_and_immutable_tree_preserved=True,
             cold_registrations_db_sha256=source.sha(db_before), new_version_cas_requires_current_revision=True,
             no_skill_or_mcp_activity_launched=True)


@pytest.mark.skipif(os.name != "nt", reason="native Windows directory identity")
def test_exact_old_managed_external_project_workspace_retains_path_across_program_slot(tmp_path):
    from core.shared import windows_command_tools

    old = seed(tmp_path, "command-workspace", exact=A13)
    program = PINS[A13][0].parent
    old_descriptor = program / "runtime/windows-command-sandbox/manifest.json"
    next_program = tmp_path / "metadata-only-target-program"
    next_descriptor = next_program / "runtime/windows-command-sandbox/manifest.json"
    next_descriptor.parent.mkdir(parents=True)
    next_descriptor.write_bytes(old_descriptor.read_bytes())
    (next_program / windows_command_tools.JAVA_SLOT).mkdir(parents=True)

    expected = old["command_workspace"]
    first = source.command_workspace(tmp_path, program)
    later_slot = source.command_workspace(tmp_path, next_program)
    assert first == expected
    assert later_slot["cache_id"] == windows_command_tools.TOOLSET_ID != expected["cache_id"]
    assert {key: value for key, value in later_slot.items() if key != "cache_id"} == {
        key: value for key, value in expected.items() if key != "cache_id"}
    assert source.command_workspace(tmp_path, next_program) == later_slot
    evidence("command-workspace-a13", old, old_managed_grant_path_and_file_preserved=True,
             isolated_workspace_hash=expected["relative_workspace"].split("/")[1],
             old_grant_sha256=expected["grant_sha256"], old_material_sha256=expected["material_sha256"],
             target_slot_metadata_only_cache_identity_changed_without_relocation=True,
             different_workspace_denied=True, no_native_sandbox_or_commands_launched=True)


def test_exact_old_beichen_runtime_state_recovers_only_owned_pending_rows(tmp_path):
    old = seed(tmp_path, "beichen-runtime-state", exact=A13)
    expected = old["runtime_state"]
    database = tmp_path / source.BEICHEN_RUNTIME_DB

    def schema_witness():
        with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as conn:
            assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            assert conn.execute("SELECT value FROM schema_meta WHERE key='schema_version'").fetchall() == [("31",)]
            return conn.execute("SELECT type, name, tbl_name, sql FROM sqlite_schema ORDER BY type, name").fetchall()

    def read(repo):
        return {role: repo.inspect(row["intent_id"]).model_dump(mode="json") for role, row in expected.items()}

    original_schema = schema_witness()
    with source.beichen_runtime_state(tmp_path) as state:
        repo = state.outbound_intents
        assert read(repo) == expected
        assert not state.recovered_outbound_uncertain
        assert not repo.list_pending_terminal_events()
        state.start_cognition()
        observed = read(repo)
        assert observed["acked"] == expected["acked"]
        for role, status in (("leased", "queued"), ("sending", "publication_uncertain")):
            row = observed[role]
            revision = expected[role]["revision"] + 1
            uncertain = role == "sending"
            assert row == {**expected[role], "status": status, "revision": revision,
                           "terminal_revision": revision if uncertain else None, "lease_id": None,
                           "lease_consumer_id": None, "lease_expires_at": None, "updated_at": row["updated_at"],
                           "terminal_event_pending": uncertain,
                           "error_code": "outbound_recovered_after_send_boundary" if uncertain else None}
        [recovered] = state.recovered_outbound_uncertain
        assert recovered.model_dump(mode="json") == observed["sending"]
        assert repo.list_pending_terminal_events() == (recovered,)
        fresh, _ = source.add_synthetic_outbound_intent(state, "new-explicit-offline-intent")
        assert fresh.status.value == "queued"

    with source.beichen_runtime_state(tmp_path) as state:
        state.start_cognition()
        assert not state.recovered_outbound_uncertain
        assert read(state.outbound_intents) == observed
        assert state.outbound_intents.list_pending_terminal_events() == (recovered,)
        assert state.outbound_intents.inspect(fresh.intent_id) == fresh
    assert schema_witness() == original_schema
    evidence("beichen-runtime-state-a13", old, exact_keys=["leaf:beichen.runtime_state/sqlite"],
             qualification_detail="bounded offline outbound-intent branch, not installed or authenticated Hub",
             original_schema_31_integrity_and_schema_unchanged=True, original_ack_and_receipt_unchanged=True,
             old_pending_pre_effect_requeued_only_in_database=True,
             original_send_boundary_uncertain_not_resent=True, second_cold_start_no_duplicate_recovery=True,
             distinct_new_intent_has_native_cold_read=True, connector_provider_and_dispatch_calls=0)


def test_exact_old_managed_ocr_content_credentials_cold_read_without_execution(tmp_path):
    from core.llm_core.ocr.credentials import OcrCredentialError

    old = seed(tmp_path, "ocr-content-credentials", exact=A13)
    expected = old["ocr_content"]
    root = tmp_path / source.OCR_CONTENT_ROOT

    def files():
        return {file.relative_to(root).as_posix(): source.sha(file.read_bytes()) for file in root.rglob("*") if file.is_file()}

    original = files()
    assert any(path.startswith("credentials/") for path in original)
    assert any(path.startswith("snapshots/") for path in original)
    model = source.OCR_FIXTURE_MODEL
    owner = source.ocr_content_store(tmp_path)
    view = owner.prepare_frozen_now(model)
    assert view.state == "ready" and view.credential.model_dump(mode="json") == expected
    assert not owner.preparer_thread_active
    binding = owner.credential_for_frozen_execution(model, expected["model_digest_sha256"], expected["dependency_digest_sha256"])
    owner.verify_execution_content(binding)
    assert files() == original
    with pytest.raises(OcrCredentialError, match="model_snapshot_changed"):
        owner.credential_for_frozen_execution(model, "f" * 64, expected["dependency_digest_sha256"])

    foreign = tmp_path / "other-identity"
    foreign.mkdir()
    foreign_owner = source.ocr_content_store(foreign)
    foreign_view = foreign_owner.prepare_frozen_now(model)
    assert foreign_view.state == "unavailable" and foreign_view.credential is None
    with pytest.raises(OcrCredentialError, match="model_snapshot_changed"):
        foreign_owner.credential_for_frozen_execution(model, expected["model_digest_sha256"], expected["dependency_digest_sha256"])
    assert files() == original

    (tmp_path / "synthetic-ocr-input/test-weights.bin").write_bytes(b"Separate fictional new material, still not executable.")
    changed = source.ocr_content_store(tmp_path, "target-v2").prepare_frozen_now(model)
    assert changed.state == "ready" and changed.credential.source_revision == "target-v2"
    assert changed.credential.model_digest_sha256 != expected["model_digest_sha256"]
    final = source.ocr_content_store(tmp_path, "target-v2")
    assert final.prepare_frozen_now(model).credential == changed.credential
    final.verify_execution_content(changed.credential)
    after = files()
    assert all(after.get(path) == digest for path, digest in original.items() if path.startswith("snapshots/"))
    evidence("ocr-content-credentials-a13", old, exact_keys=["leaf:beichen.ocr/managed-credentials"],
             qualification_detail="content integrity descriptor, not OS or provider credentials or supervised identity wiring",
             original_v3_model_directory_and_credential_byte_stable=True,
             digest_and_foreign_identity_misses_denied=True, new_model_digest_cold_read=True,
             orig_snapshot_material_kept=True, no_inference_provider_io_or_credential_manager_access=True)
