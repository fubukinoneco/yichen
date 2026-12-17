"""Isolated source-to-source native history replay, not an installed upgrade test."""

import json
import os
import socket
import sqlite3
import subprocess
import sys
import threading
import time
from contextlib import closing
from hashlib import sha256
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[2]
EXPORT = ROOT / ".validation/w23t03/public-source-final"
EXPORT_DIGEST = "8593555366216d9fab9af4c6362d5816c4bfd5eca25cba0f5e5cc43a986cbc5d"
WRITER = "core/beichen_hub/conversation_history.py"
NATIVE = "conversation_history.sqlite3"
FRAMEWORK = "framework_conversation_history.sqlite3"
CITATIONS = "conversation_native_public_citations"
MESSAGE_TABLES = ("conversation_sessions", "conversation_messages", "conversation_history_quarantine")
NATIVE_TABLES = (*MESSAGE_TABLES, "conversation_native_sessions", "conversation_native_session_mutations")
OWNER = {"source_workspace_id": "workspace-01", "actor_id": "person-01"}
HISTORY = {"workspace_id": "yichen.desktop.history.v1", "actor_id": OWNER["actor_id"]}
FRAMEWORK_QUERY = {"workspace_id": "framework-fixture", "actor_id": "framework-fixture", "session_id": "framework-fixture"}
CREATE = {"mutation_id": "a" * 32, "target": {"kind": "beichen"}, "title": "Existing synthetic reading chat"}
OLD_REQUEST, ROOT_REQUEST, NEW_REQUEST = ("conversation-" + f"{i:016x}" for i in (101, 102, 103))
URL = "https://example.com/Persistence"
SOURCE = "web-source:" + sha256(URL.encode("ascii")).hexdigest()
FINAL = f"The synthetic reading record agrees. [[cite:{SOURCE}]]"
TEXT_DIGEST = sha256(FINAL.encode("ascii")).hexdigest()
CITATION = {"source_ref": SOURCE, "url": URL}
EXCERPT = "Fixture-only page body; not a history field."


def _db(root, filename=NATIVE):
    return root / "runtime_state" / "beichen_hub" / filename


def _readonly(path):
    return closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True))


def _inventory(root, filename, tables):
    with _readonly(_db(root, filename)) as connection:
        schema = {row[1]: row for row in connection.execute("SELECT type, name, tbl_name, sql FROM sqlite_schema")}
        records = {table: connection.execute(f"SELECT * FROM {table} ORDER BY rowid").fetchall() for table in tables}
    return schema, records


def _associated_rows(root):
    with _readonly(_db(root)) as connection:
        return connection.execute(
            """SELECT c.message_sequence, m.message_id, m.request_id, m.role, m.workspace_id,
                      m.actor_id, m.session_id, c.source_workspace_id, c.text_sha256, c.citations_json
               FROM conversation_native_public_citations c
               LEFT JOIN conversation_messages m ON m.sequence = c.message_sequence
               ORDER BY c.message_sequence"""
        ).fetchall()


def _read_args(session_id, request_id):
    return OWNER | {"session_id": session_id, "request_id": request_id, "text_sha256": TEXT_DIGEST}


def _seed(writer, data, _session_id):
    native = writer(data)
    summary = native.mutate_native_session(**OWNER, operation="create", request=CREATE)["session"]
    session_id = summary["session"]["conversation_id"]
    for role, text in (("user", "Which record was filed?"), ("assistant", FINAL)):
        native.record_message(
            **HISTORY, session_id=session_id, request_id=OLD_REQUEST, message_id=f"{OLD_REQUEST}:{role}",
            role=role, text=text, attachments=[], blocks=[{"kind": "text", "text": text}],
        )
    framework = writer(data, filename=FRAMEWORK)
    framework.record_message(
        **FRAMEWORK_QUERY, request_id="framework-request", message_id="framework-request:user",
        role="user", text="Existing framework history.", attachments=[],
    )
    return {
        "session": summary,
        "history": native.list_messages(**HISTORY, session_id=session_id),
        "framework_history": framework.list_messages(**FRAMEWORK_QUERY),
    }


def _cold_read(writer, data, session_id):
    native = writer(data)
    framework = writer(data, filename=FRAMEWORK)
    return {
        "old_citations": native.native_public_citations(**_read_args(session_id, OLD_REQUEST)),
        "new_citations": native.native_public_citations(**_read_args(session_id, NEW_REQUEST)),
        "history": native.list_messages(**HISTORY, session_id=session_id),
        "open": native.list_native_sessions(**OWNER, request={"state": "open", "cursor": None})["sessions"],
        "closed": native.list_native_sessions(**OWNER, request={"state": "closed", "cursor": None})["sessions"],
        "framework_history": framework.list_messages(**FRAMEWORK_QUERY),
    }


def _in_fresh_process(source, data, action, session_id=""):
    driver = """
import json, os, runpy, sys
from pathlib import Path
source, fixture, data, action, session, dependencies = sys.argv[1:]
sys.path[:0] = [source, *json.loads(dependencies)]
from core.beichen_hub import conversation_history
assert Path(conversation_history.__file__).resolve() == Path(source, 'core/beichen_hub/conversation_history.py')
result = runpy.run_path(fixture)[action](conversation_history.ConversationHistoryStore, Path(data), session)
print(json.dumps({'pid': os.getpid(), **result}, ensure_ascii=True))
"""
    # -I ignores PYTHONPATH; forward only the test runner's explicit dependency paths.
    dependencies = [str(Path(p).resolve()) for p in os.environ.get("PYTHONPATH", "").split(os.pathsep) if p]
    result = subprocess.run(
        [sys.executable, "-I", "-B", "-c", driver, str(source), __file__, str(data),
         action, session_id, json.dumps(dependencies)],
        cwd=data.parent, capture_output=True, encoding="utf-8", timeout=45, check=False,
    )
    assert result.returncode == 0, (result.stdout, result.stderr)
    return json.loads(result.stdout)


def _predecessor():
    source = EXPORT / "tree"
    if not source.is_dir():
        return ROOT, {"kind": "synthetic_current_schema_without_citation_table"}
    receipt = (EXPORT / "receipt.json").read_bytes()
    assert sha256(receipt).hexdigest() == EXPORT_DIGEST
    writer, = [row for row in json.loads(receipt)["files"] if row["path"] == WRITER]
    payload = (source / WRITER).read_bytes()
    assert (len(payload), sha256(payload).hexdigest()) == (writer["size_bytes"], writer["sha256"])
    return source, {"kind": "frozen_w23t03_source", "export_receipt_sha256": EXPORT_DIGEST,
                    "writer_sha256": writer["sha256"]}


def _copy_databases(source, destination):
    for filename in (NATIVE, FRAMEWORK):
        target = _db(destination, filename)
        assert not target.exists()
        target.parent.mkdir(parents=True, exist_ok=True)
        with _readonly(_db(source, filename)) as original, closing(sqlite3.connect(target)) as copy:
            original.backup(copy)


def _deliver(tmp_path, data, session_id, monkeypatch):
    from core.beichen_hub.bootstrap_contracts import BootstrapEffectsGate, BootstrapProgressSink
    from core.beichen_hub.contracts import HubResponseKind, ResponseDeliveryStatus
    from core.beichen_hub.public_web import PUBLIC_WEB_CAPABILITY, PUBLIC_WEB_POLICY_OPERATION, PUBLIC_WEB_TOOL
    from core.beichen_hub.sidecar import SidecarRoots
    from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError, SidecarRequest
    from core.llm_core.remote_call.http_transport import HttpTransport

    from .test_deepseek_default_channel import USER_FLASH_MODEL
    from .test_native_text_stream import _native_payload
    from .test_sidecar_application import (
        CaptureResponder, _TrustedActivityHostGateway, _pin_test_primary_chat, conversation_request, resource_fixture,
    )
    from .test_tool_approval_directory_access import review_arguments

    roots = SidecarRoots.resolve(str(data), str(resource_fixture(tmp_path / "resources")))
    _pin_test_primary_chat(roots)
    channels_path = roots.resource_root / "core/llm_core/config/channels.json"
    channels = json.loads(channels_path.read_text(encoding="utf-8"))
    channel = next(row for row in channels["channels"] if row["channel_id"] == "deepseek")
    fixture_credential = "YICHEN_LLM_DEEPSEEK_CITE_COMPAT_FIXTURE"
    channel.update(
        enabled=True, credential_ref=f"env:{fixture_credential}", base_url="https://provider.invalid",
        models=[{**USER_FLASH_MODEL, "default_parameters": {"thinking": {"type": "enabled"}}}],
    )
    channels_path.write_text(json.dumps(channels), encoding="utf-8")
    roles_path = _db(data).with_name("native_frontend.json")
    roles = json.loads(roles_path.read_text(encoding="utf-8"))
    roles["roles"]["primary_chat"].update(channel_id="deepseek", model_id="deepseek_flash")
    roles_path.write_text(json.dumps(roles), encoding="utf-8")

    receipt = {"url": URL, "source_identity_ref": SOURCE, "body_excerpt": EXCERPT,
               "content_sha256": sha256(EXCERPT.encode("ascii")).hexdigest()}
    reads, wires = [], []

    class Host(_TrustedActivityHostGateway):
        def request(self, *, parent_request_id, operation, payload, timeout_seconds=30.0):
            if operation == PUBLIC_WEB_POLICY_OPERATION:
                raise SidecarHostGatewayError("sidecar.host_response_invalid")
            if operation == PUBLIC_WEB_CAPABILITY:
                reads.append((parent_request_id, payload))
                return dict(receipt)
            return super().request(parent_request_id=parent_request_id, operation=operation,
                                   payload=payload, timeout_seconds=timeout_seconds)

    def wire(_transport, method, path, *, json_body, **_options):
        assert (method, path, json_body["model"]) == ("POST", "/chat/completions", "deepseek-v4-flash")
        messages = json_body["messages"]
        paired = {call["id"]: call["function"]["name"] for item in messages if item["role"] == "assistant"
                  for call in item.get("tool_calls", [])}
        results = {item["tool_call_id"]: json.loads(item["content"]) for item in messages if item["role"] == "tool"}
        index = len(wires)
        wires.append(results)
        if index == 5:
            assert paired["cite-compat-call-4"] == PUBLIC_WEB_TOOL
            assert results["cite-compat-call-4"] == {"status": "succeeded", "output": receipt}
            message, finish = {"content": FINAL}, "stop"
        else:
            assert not reads
            if index == 0:
                name, args = "beichen_describe_capability", {"name": PUBLIC_WEB_CAPABILITY}
            elif index == 2:
                name, args = "beichen_describe_capability", {"name": "beichen.tool_approval.review"}
            elif index == 3:
                name = "review_tool_approval"
                args = review_arguments(results["cite-compat-call-1"]["output"]["review_reference"])
            else:
                name, args = PUBLIC_WEB_TOOL, {"url": URL}
            assert name in {tool["function"]["name"] for tool in json_body["tools"]}
            message, finish = {"reasoning_content": f"fixture-{index}", "tool_calls": [{
                "id": f"cite-compat-call-{index}", "type": "function",
                "function": {"name": name, "arguments": json.dumps(args)},
            }]}, "tool_calls"
        return {"id": f"cite-compat-reply-{index}", "choices": [{"message": message, "finish_reason": finish}]}

    original_connect, original_connect_ex = socket.socket.connect, socket.socket.connect_ex
    original_lookup, original_socketpair = socket.getaddrinfo, socket.socketpair
    pair_state = threading.local()

    def socketpair(*args, **kwargs):
        pair_state.active = True
        try:
            return original_socketpair(*args, **kwargs)
        finally:
            pair_state.active = False

    def check_endpoint(endpoint):
        # Windows asyncio implements its private self-pipe with loopback TCP.
        assert getattr(pair_state, "active", False) and endpoint[0] in {"127.0.0.1", "::1"}, (
            "the offline fixture must not connect to a network service"
        )

    def connect(sock, endpoint):
        check_endpoint(endpoint)
        return original_connect(sock, endpoint)

    def connect_ex(sock, endpoint):
        check_endpoint(endpoint)
        return original_connect_ex(sock, endpoint)

    def lookup(host, *args, **kwargs):
        assert host in {None, "127.0.0.1", "::1"}, "unexpected name resolution in offline fixture"
        return original_lookup(host, *args, **kwargs)

    monkeypatch.setenv(fixture_credential, "synthetic-never-transmitted")
    monkeypatch.setattr(HttpTransport, "request_json", wire)
    monkeypatch.setattr(socket.socket, "connect", connect)
    monkeypatch.setattr(socket.socket, "connect_ex", connect_ex)
    monkeypatch.setattr(socket, "getaddrinfo", lookup)
    monkeypatch.setattr(socket, "socketpair", socketpair)
    sidecar = SidecarApplicationRuntime(roots)
    trace = conversation_request(ROOT_REQUEST).trace

    def call(operation, request_id, payload):
        reply = CaptureResponder()
        sidecar.handle(SidecarRequest(request_id, operation, trace, payload, 96 * 1024), reply, threading.Event())
        assert reply.failure is None and reply.result is not None, (reply.failure, reply.events)
        return reply

    def submit(request_id, *, text="", **interaction):
        payload = _native_payload(request_id)
        del payload["native_visible_text_stream"]
        payload.update(text=text, session_id=session_id, **interaction)
        payload["beichen_trusted_host_scope"]["desktop_session_id"] = session_id
        reply = call("conversation.submit", request_id, payload)
        events = list(reply.events)
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            reply = call("conversation.poll", "cite-compat-poll", {"request_id": request_id})
            events.extend(reply.events)
            if reply.result["status"] != "pending":
                return reply.result, events
            time.sleep(0.02)
        pytest.fail(f"No isolated native terminal: {events!r}")

    try:
        sidecar.bind_bootstrap_contracts(BootstrapEffectsGate(1), BootstrapProgressSink())
        sidecar.bind_native_owner_person(OWNER["actor_id"])
        sidecar.start(host_gateway=Host())
        sidecar.grant_bootstrap_effects("1" * 64)
        pending, events = submit(ROOT_REQUEST, text="Read the fixture publication.")
        assert pending["status"] == "waiting_for_interaction"
        prompt, = [item for kind, item in events if kind == "status" and item["kind"] == "confirmation_request"]
        assert URL in str(prompt) and not reads and _associated_rows(data) == []
        done, events = submit(NEW_REQUEST, interaction_response={
            "run_id": prompt["run_id"], "interaction_id": prompt["interaction_id"],
            "kind": "confirmation", "decision": "accepted",
        })
        assert done["status"] == "completed" and done["run_id"] == pending["run_id"]
        assert ("delta", {"kind": "text", "text": FINAL}) in events
        assert reads == [(NEW_REQUEST, {"url": URL})] and len(wires) == 6
        application = sidecar.application
        ack, = [item for item in application.runtime.inspect_run_responses(done["run_id"])
                if item.response is not None and item.response.kind == HubResponseKind.FINAL]
        assert ack.status == ResponseDeliveryStatus.DELIVERED
        (execution, result, proof), = application.runtime_state.tool_executions.delivered_public_web_results(done["run_id"])
        assert execution.provider_call_id == "cite-compat-call-4" and result.output == receipt
        assert proof.delivered_run_id == done["run_id"]
        private = call("conversation.session_citations", "cite-compat-read", {
            **OWNER, "worker_generation": 1, "request": {
                "session_id": session_id, "request_id": NEW_REQUEST, "text_sha256": TEXT_DIGEST,
            },
        })
        assert private.result == {"citations": [CITATION]}
        return {"run_id": done["run_id"], "response_id": ack.response_id, "response_status": ack.status,
                "provider_call_id": execution.provider_call_id, "tool_receipt_id": proof.receipt_id,
                "provider_request_id": proof.provider_request_id, "request_id": NEW_REQUEST}
    finally:
        sidecar.stop()


def test_native_citation_source_upgrade_commit_close_and_restore(tmp_path, monkeypatch):
    from core.beichen_hub.conversation_history import ConversationHistoryStore, ConversationHistoryStoreError

    active = tmp_path / "active"
    source, predecessor = _predecessor()
    original = _in_fresh_process(source, active, "_seed")
    if source == ROOT:
        # Portable control when the frozen source export is unavailable. This is not a historical writer.
        with closing(sqlite3.connect(_db(active))) as connection, connection:
            connection.execute(f"DROP TABLE {CITATIONS}")

    baseline_schema, baseline_rows = _inventory(active, NATIVE, NATIVE_TABLES)
    framework_before = _inventory(active, FRAMEWORK, MESSAGE_TABLES)
    assert CITATIONS not in baseline_schema and CITATIONS not in framework_before[0]
    assert len(baseline_rows["conversation_messages"]) == len(original["history"]["messages"]) == 2
    assert len(framework_before[1]["conversation_messages"]) == 1

    summary = original["session"]
    session = summary["session"]
    session_id = session["conversation_id"]
    store = ConversationHistoryStore(active)
    new_schema, new_rows = _inventory(active, NATIVE, NATIVE_TABLES)
    assert new_schema.pop(CITATIONS)[0] == "table"
    assert new_schema == baseline_schema and new_rows == baseline_rows
    assert store.list_messages(**HISTORY, session_id=session_id) == original["history"]
    assert store.native_public_citations(**_read_args(session_id, OLD_REQUEST)) == []
    assert _associated_rows(active) == []

    with monkeypatch.context() as isolated:
        delivered = _deliver(tmp_path, active, session_id, isolated)
    associated, = _associated_rows(active)
    sequence, *identity, encoded = associated
    assert sequence > max(row[0] for row in baseline_rows["conversation_messages"])
    assert identity == [f"{NEW_REQUEST}:assistant", NEW_REQUEST, "assistant", HISTORY["workspace_id"],
                        OWNER["actor_id"], session_id, OWNER["source_workspace_id"], TEXT_DIGEST]
    assert json.loads(encoded) == [CITATION]
    opened = _in_fresh_process(ROOT, active, "_cold_read", session_id)
    assert opened["pid"] != os.getpid()
    assert opened["new_citations"] == [CITATION] and opened["old_citations"] == []
    assert opened["open"] == [summary] and opened["closed"] == []
    assert opened["history"]["messages"][:2] == original["history"]["messages"]
    assert EXCERPT not in json.dumps(opened["history"])
    assert opened["history"]["messages"][-1]["text"] == FINAL
    assert opened["framework_history"] == original["framework_history"]
    assert _inventory(active, FRAMEWORK, MESSAGE_TABLES) == framework_before
    _copy_databases(active, tmp_path / "open-backup")

    close = {"mutation_id": "c" * 32, "session": session, "expected_revision": 1}
    # Abort the receipt insert after the close has changed state and deleted the citation in the same transaction.
    with closing(sqlite3.connect(_db(active))) as connection, connection:
        connection.execute(f"""CREATE TRIGGER fail_close_receipt BEFORE INSERT ON conversation_native_session_mutations
            BEGIN
                SELECT RAISE(ABORT, 'fixture did not reach the end of close')
                WHERE NOT EXISTS (SELECT 1 FROM conversation_native_sessions WHERE state = 'closed' AND revision = 2)
                    OR EXISTS (SELECT 1 FROM {CITATIONS});
                SELECT RAISE(ABORT, 'fixture close receipt rejected');
            END""")
    with pytest.raises(ConversationHistoryStoreError) as raised:
        store.mutate_native_session(**OWNER, operation="close", request=close)
    assert isinstance(raised.value.__cause__, sqlite3.IntegrityError)
    assert str(raised.value.__cause__) == "fixture close receipt rejected"
    assert store.list_native_sessions(**OWNER, request={"state": "open", "cursor": None})["sessions"] == [summary]
    assert store.native_public_citations(**_read_args(session_id, NEW_REQUEST)) == [CITATION]
    assert _associated_rows(active) == [associated]
    with closing(sqlite3.connect(_db(active))) as connection, connection:
        assert connection.execute(
            "SELECT 1 FROM conversation_native_session_mutations WHERE mutation_id = ?", (close["mutation_id"],),
        ).fetchone() is None
        connection.execute("DROP TRIGGER fail_close_receipt")

    closed = store.mutate_native_session(**OWNER, operation="close", request=close)
    assert closed["session"]["state"] == "closed" and closed["session"]["revision"] == 2
    assert store.mutate_native_session(**OWNER, operation="close", request=close) == closed
    with pytest.raises(ValueError, match="beichen.conversation_session_closed"):
        store.record_native_public_citations(
            **OWNER, session_id=session_id, request_id=NEW_REQUEST, delivered_text=FINAL, citations=[CITATION],
        )
    assert _associated_rows(active) == []
    finalized = _in_fresh_process(ROOT, active, "_cold_read", session_id)
    assert finalized["open"] == [] and finalized["closed"] == [closed["session"]]
    assert finalized["old_citations"] == finalized["new_citations"] == []
    assert finalized["history"] == opened["history"] and finalized["framework_history"] == opened["framework_history"]
    _copy_databases(active, tmp_path / "closed-backup")

    restored_pids = {}
    for state, expected in (("open", opened), ("closed", finalized)):
        restored = tmp_path / f"{state}-restored"
        _copy_databases(tmp_path / f"{state}-backup", restored)
        readback = _in_fresh_process(ROOT, restored, "_cold_read", session_id)
        restored_pids[state] = readback.pop("pid")
        assert readback == {key: value for key, value in expected.items() if key != "pid"}
        assert _associated_rows(restored) == ([associated] if state == "open" else [])
        assert _inventory(restored, FRAMEWORK, MESSAGE_TABLES) == framework_before
        with _readonly(_db(restored)) as connection:
            assert connection.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
            assert connection.execute("PRAGMA foreign_key_check").fetchall() == []

    if output := os.environ.get("YICHEN_ARTIFACT_EVIDENCE"):
        with (Path(output) / "cite-compat-receipt.json").open("x", encoding="utf-8") as handle:
            json.dump({
                "scope": "Windows source replay with synthetic history, host and provider; no installed upgrade",
                "predecessor": predecessor | {"writer_pid": original["pid"], "native_messages": 2, "framework_messages": 1},
                "first_open": {"added_native_table": CITATIONS, "native_backfilled_rows": 0, "framework_schema_changed": False},
                "delivery": delivered | {"message_sequence": sequence, "text_sha256": TEXT_DIGEST, "citation": CITATION},
                "close": {"late_receipt_abort_rolled_back": True, "revision": 2, "late_write_denied": True},
                "cold_read_pid": {"open": opened["pid"], "closed": finalized["pid"]},
                "sqlite_backup_restore_pid": restored_pids,
                "sqlite_restore_verified": {"open_citations": 1, "closed_citations": 0, "integrity_and_fk": "ok"},
            }, handle, indent=2)
