from __future__ import annotations

import hashlib
import importlib
import json
import os
import queue
import sqlite3
import subprocess
import sys
import threading
import time
from contextlib import closing, contextmanager
from io import BytesIO
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import SameActorConfirmationPolicy
from core.beichen_hub.connectors.framework import FRAMEWORK_CONNECTOR_ID, FrameworkMessage, FrameworkSettings
from core.beichen_hub.contracts import (
    HubResponse, HubResponseKind, OutboundIntentStatus, OutboundSendRequest, ResponseTextItem,
    response_id_for_emission,
)
from core.beichen_hub.coordinator import scheduling_key_for_event
from core.beichen_hub.delivery import InMemoryResponseOutboxRepository, ResponseDeliveryService
from core.beichen_hub.framework_channel import FrameworkChannelService
from core.beichen_hub.framework_pdi import PDI_ROUTE
from core.beichen_hub.outbound import OutboundMessagingController, OutboundRouteRegistry, stable_outbound_route
from core.beichen_hub.runtime import BeichenHubRuntime
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime
from core.beichen_hub.sidecar_protocol import (
    SIDECAR_PROTOCOL_VERSION, SidecarProtocolServer, SidecarRequest, SidecarResponder, _FrameWriter,
)
from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService
from core.beichen_hub.xingshi_graph import sqlite_database


WORKSPACE = "a" * 32
TOKEN = "f" * 64  # Synthetic per-process fixture, not a user's token.
CLAIM = "framework.responses.claim"
BUSY = "framework.response_claim_busy"
CLAIM_PAYLOAD = {"workspace_id": WORKSPACE, "limit": 1}
SEGMENTED_REPLY = "A" * 4000 + "B"


class _UnusedProcessor:
    def process(self, _context):
        raise AssertionError("the claim fixture must not invoke a model")


@contextmanager
def _state_and_channel(root, repository=None):
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(root / "state")))
    state.start()
    try:
        delivery = ResponseDeliveryService(state.response_outbox if repository is None else repository)
        runtime = BeichenHubRuntime(processor=_UnusedProcessor(), repository=state.run_repository,
                                   response_delivery=delivery)
        app = SimpleNamespace(runtime=runtime, runtime_state=state, response_delivery=delivery, outbound_messaging=(
            OutboundMessagingController(state.outbound_intents, OutboundRouteRegistry())
        ))
        app.framework_channel = FrameworkChannelService(app, data_root=root, submit_connector_event=None)
        yield state, app.framework_channel
    finally:
        state.stop()


def _enqueue(state, channel, name, repository=None, *, text=None):
    connector = channel.connector
    event = connector.bridge.to_inbound_event(connector.information(FrameworkMessage(
        workspace_id=WORKSPACE, transport="server", account_id="b" * 32,
        account_name="Fixture", conversation_id=hashlib.sha256(name.encode()).hexdigest()[:32],
        conversation_kind="direct", message_id=name, text="Synthetic claim input",
        timestamp_ms=1_700_000_000_000,
    ), display_name="Fixture", settings=FrameworkSettings()))
    registered = state.run_repository.register_event(event, scheduling_key=scheduling_key_for_event(event),
                                                     confirmation_policy=SameActorConfirmationPolicy())
    emission = "final:" + name
    response = HubResponse(
        response_id=response_id_for_emission(registered.run_id, emission), run_id=registered.run_id,
        inbound_event_id=event.event_id, sequence=1, kind=HubResponseKind.FINAL,
        reply_target=event.reply_target, items=[ResponseTextItem(text=name if text is None else text)],
    )
    (state.response_outbox if repository is None else repository).enqueue(response, emission_key=emission)
    return response.response_id


def _enqueue_outbound(state):
    route = stable_outbound_route(
        owner_id="fixture-owner", principal_id="fixture-principal", connector_id=FRAMEWORK_CONNECTOR_ID,
        connector_instance=WORKSPACE, display_label="Fixture", channel_kind="framework_direct",
        physical_target={"workspace_id": WORKSPACE, "transport": "server", "conversation_id": "c" * 32},
        route_revision=1,
    )
    repository = state.outbound_intents
    request = OutboundSendRequest(
        route_id=route.route_id, expected_route_revision=route.route_revision, text="Synthetic outbound intent",
        idempotency_key="fixture-outbound", reason="Test bounded claim admission",
    )
    prepared = repository.prepare(route=route, owner_id=route.owner_id, principal_id=route.principal_id,
                                  request=request)
    return repository.transition(prepared, expected_status=OutboundIntentStatus.PREPARED,
                                 next_status=OutboundIntentStatus.QUEUED)


def _make_expired_publication(state, channel):
    response_id = _enqueue(state, channel, "expired-published")
    outbox = state.response_outbox
    leased, = outbox.claim(consumer_id="old-consumer", lease_seconds=30)
    outbox.mark_publication_started(response_id, consumer_id=leased.consumer_id, lease_id=leased.lease_id)
    with state._database.transaction() as connection:
        connection.execute("UPDATE response_outbox SET lease_expires_at=? WHERE response_id=?",
                           ("2000-01-01T00:00:00+00:00", response_id))
    return response_id


def _assert_validation_source():
    source = os.environ.get("YICHEN_CLAIM_VALIDATION_SOURCE")
    if not source:
        return
    for name in ("framework_channel", "runtime", "delivery", "state_store.response_outbox",
                 "xingshi_graph.sqlite_database", "sidecar_application"):
        fullname = "core.beichen_hub." + name
        module = importlib.import_module(fullname)
        assert Path(module.__file__).resolve() == Path(source).joinpath(*fullname.split(".")).with_suffix(".py")


def _serve_fixture(root, contention):
    _assert_validation_source()
    with _state_and_channel(root) as (state, channel):
        after_outbox = contention.startswith("outbound-")
        if after_outbox:
            _enqueue(state, channel, "segmented-reply", text=SEGMENTED_REPLY)
            _enqueue_outbound(state)
        else:
            _make_expired_publication(state, channel)
            _enqueue(state, channel, "pending")
        database = state._database
        release = threading.Event()
        holder = None

        def start_holder():
            nonlocal holder
            acquired = threading.Event()

            def hold_admission():
                if contention.endswith("owner-lock"):
                    with database._lock:
                        acquired.set()
                        release.wait(20)
                else:
                    with closing(sqlite3.connect(database.path, isolation_level=None)) as writer:
                        writer.execute("BEGIN IMMEDIATE")
                        acquired.set()
                        release.wait(20)
                        writer.execute("ROLLBACK")

            holder = threading.Thread(target=hold_admission, daemon=True)
            holder.start()
            assert acquired.wait(5)

        if contention == "owner-lock":
            start_holder()
        if after_outbox:
            outbound = channel.application.outbound_messaging
            claim_outbound = outbound.claim

            def hold_before_outbound(**scope):
                # The first stage has already committed and marked its response for publication.
                if holder is None:
                    start_holder()
                return claim_outbound(**scope)

            outbound.claim = hold_before_outbound

        def unlock(_request, responder, _cancelled):
            release.set()
            if holder is not None:
                holder.join(timeout=2)
                assert not holder.is_alive()
            with database._lock:
                connection = database._require_connection()
                responder.complete({
                    "last_error": database._last_error,
                    "busy_timeout_ms": connection.execute("PRAGMA busy_timeout").fetchone()[0],
                    "in_transaction": connection.in_transaction,
                })

        server = _protocol_server(channel, reserved_operations={"fixture.unlock": unlock})
        try:
            server.serve(sys.stdin.buffer, sys.stdout.buffer, TOKEN)
        finally:
            release.set()
            if holder is not None:
                holder.join(timeout=2)


def _send(process, frame_type, **fields):
    frame = {"type": frame_type, "protocol_version": SIDECAR_PROTOCOL_VERSION, **fields}
    process.stdin.write(json.dumps(frame).encode("ascii") + b"\n")
    process.stdin.flush()


def _protocol_server(channel, **kwargs):
    runtime = object.__new__(SidecarApplicationRuntime)
    runtime.application = channel.application
    runtime.yichen_bridge = None
    return SidecarProtocolServer(runtime.handle, **kwargs)


def _request(process, request_id, operation, payload, *, max_output_bytes=4096):
    _send(process, "request", request_id=request_id, operation=operation, payload=payload,
          trace={"trace_id": "d" * 32, "span_id": "e" * 16}, max_output_bytes=max_output_bytes)


@contextmanager
def _wire_sidecar(root, contention):
    process = subprocess.Popen(
        [sys.executable, "-B", str(Path(__file__).resolve()), "--fixture", str(root), contention],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        env={**os.environ, "PYTHONPATH": os.pathsep.join(sys.path)},
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
    )
    frames = queue.Queue()

    def read_output():
        for line in process.stdout:
            frames.put(json.loads(line))
        frames.put(None)

    reader = threading.Thread(target=read_output, daemon=True)
    reader.start()

    def receive(timeout):
        try:
            frame = frames.get(timeout=timeout)
        except queue.Empty:
            pytest.fail(f"{contention}: no terminal frame within {timeout:.1f}s while contention was held")
        if frame is None:
            pytest.fail(f"sidecar fixture stopped: {process.stderr.read().decode(errors='replace')}")
        return frame

    try:
        _send(process, "hello", session_token=TOKEN)
        assert receive(20)["type"] == "hello_accepted"
        yield process, receive
    finally:
        if process.poll() is None:
            try:
                _send(process, "shutdown")
            except BrokenPipeError:
                pass
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
        reader.join(timeout=2)
        process.stdin.close()
        process.stdout.close()
        process.stderr.close()


def _rows(connection):
    return connection.execute("""
        SELECT response_id, status, consumer_id, lease_id, lease_expires_at, attempt_count,
            publication_started_at, last_error_code, updated_at, prepared_delivery
        FROM response_outbox ORDER BY rowid
    """).fetchall()


def _outbound_rows(connection):
    return connection.execute("""
        SELECT intent_id, status, revision, lease_id, lease_consumer_id, lease_expires_at, payload_sha256
        FROM outbound_intents ORDER BY rowid
    """).fetchall()


@pytest.mark.parametrize("contention", ["owner-lock", "independent-writer"])
def test_claim_contention_returns_retryable_failure_without_mutation_and_worker_survives(tmp_path, contention):
    _assert_validation_source()
    with _wire_sidecar(tmp_path, contention) as (process, receive), closing(sqlite3.connect(
        tmp_path / "state/runtime_state.sqlite3", isolation_level=None,
    )) as connection:
        assert connection.execute("PRAGMA journal_mode").fetchone() == ("wal",)
        if contention == "independent-writer":
            connection.execute("BEGIN IMMEDIATE")
        before = _rows(connection)
        assert [(row[1], row[5], row[6] is not None) for row in before] == [
            ("leased", 1, True), ("pending", 0, False),
        ]
        started = time.monotonic()
        _request(process, "busy-claim", CLAIM, CLAIM_PAYLOAD)
        failure = receive(1.5)
        elapsed = time.monotonic() - started
        print(f"{contention}: typed retryable failure in {elapsed * 1000:.1f} ms")
        assert failure == {
            "type": "failure", "protocol_version": SIDECAR_PROTOCOL_VERSION,
            "request_id": "busy-claim", "sequence": 0, "code": BUSY, "retryable": True,
        }
        assert _rows(connection) == before
        if contention == "independent-writer":
            connection.execute("ROLLBACK")
        _request(process, "unlock", "fixture.unlock", {})
        unlocked = receive(2)
        assert unlocked["payload"] == {"last_error": None, "busy_timeout_ms": 5000, "in_transaction": False}
        _request(process, "retry-claim", CLAIM, CLAIM_PAYLOAD)
        retried = receive(2)
        assert retried["type"] == "result" and retried["request_id"] == "retry-claim"
        delivery, = retried["payload"]["deliveries"]
        assert delivery["response_id"] == before[1][0]
        assert delivery["text"] == "pending"
        expired, pending = _rows(connection)
        assert expired[1:6] == ("publication_uncertain", None, None, None, 1)
        assert expired[7] == "response_lease_expired_after_publication_started"
        assert pending[1] == "leased" and pending[3] == delivery["lease_token"] and pending[5] == 1
        assert process.poll() is None


@pytest.mark.parametrize("contention", ["outbound-owner-lock", "outbound-independent-writer"])
def test_outbound_claim_contention_preserves_prepared_responses_and_defers_only_intents(tmp_path, contention):
    with _wire_sidecar(tmp_path, contention) as (process, receive), closing(sqlite3.connect(
        tmp_path / "state/runtime_state.sqlite3", isolation_level=None,
    )) as connection:
        before = _outbound_rows(connection)
        assert len(before) == 1 and before[0][1:6] == ("queued", 2, None, None, None)
        response_id = _rows(connection)[0][0]
        payload = {**CLAIM_PAYLOAD, "limit": 3}
        started = time.monotonic()
        _request(process, "claim-with-outbound-busy", CLAIM, payload, max_output_bytes=8192)
        result = receive(1.5)
        print(f"{contention}: prepared response returned in {(time.monotonic() - started) * 1000:.1f} ms")
        assert result["type"] == "result" and result["request_id"] == "claim-with-outbound-busy"
        assert set(result["payload"]) == {"deliveries"}
        delivery, = result["payload"]["deliveries"]
        assert delivery["response_id"] == response_id
        assert [segment["text"] for segment in delivery["segments"]] == [SEGMENTED_REPLY[:-1], "B"]
        assert [segment["publication_id"] for segment in delivery["segments"]] == [
            f"{response_id}:part:0", f"{response_id}:part:1",
        ]
        leased, = _rows(connection)
        assert leased[1] == "leased" and leased[3] == delivery["lease_token"]
        assert leased[5] == 1 and leased[6] is not None
        assert json.loads(leased[9]) == {
            "framework_next_ordinal": 0, "framework_segment_count": 2, "framework_batch_size": 2,
        }
        assert _outbound_rows(connection) == before

        _request(process, "unlock", "fixture.unlock", {})
        unlocked = receive(2)
        assert unlocked["payload"] == {"last_error": None, "busy_timeout_ms": 5000, "in_transaction": False}
        _request(process, "next-claim", CLAIM, payload)
        retried = receive(2)
        assert retried["type"] == "result" and retried["request_id"] == "next-claim"
        outbound, = retried["payload"]["deliveries"]
        assert outbound["response_id"] == f"intent:{before[0][0]}"
        assert outbound["text"] == "Synthetic outbound intent"
        intent, = _outbound_rows(connection)
        assert intent[1] == "sending" and str(intent[2]) == outbound["lease_token"]
        assert _rows(connection) == [leased] and process.poll() is None

        for request_id, sent in (("settle-response", delivery), ("settle-intent", outbound)):
            _request(process, request_id, "framework.responses.settle", {
                "response_id": sent["response_id"], "lease_token": sent["lease_token"], "status": "delivered",
                "segments": [{"ordinal": part["ordinal"], "platform_message_id": part["publication_id"]}
                             for part in sent["segments"]],
            })
            settled = receive(2)
            assert settled["type"] == "result" and settled["request_id"] == request_id
        assert _rows(connection)[0][1] == "delivered"
        assert _outbound_rows(connection)[0][1] == "acked"
        _request(process, "no-duplicates", CLAIM, payload)
        assert receive(2)["payload"] == {"deliveries": []}


def _dispatch_claim(channel, payload=CLAIM_PAYLOAD):
    output = BytesIO()
    request = SidecarRequest("claim", CLAIM, {"trace_id": "d" * 32, "span_id": "e" * 16}, payload, 4096)
    responder = SidecarResponder(request, _FrameWriter(output))
    _protocol_server(channel)._run_request(request, responder, threading.Event())
    return json.loads(output.getvalue())


def _assert_unknown_failure(frame):
    assert frame["type"] == "failure" and frame["code"] == "sidecar.handler_failed"
    assert frame["retryable"] is False


class _ConnectionProbe:
    def __init__(self, connection, before_execute):
        self._connection = connection
        self._before_execute = before_execute

    def __getattr__(self, name):
        return getattr(self._connection, name)

    def execute(self, statement, parameters=()):
        self._before_execute(self._connection, statement.lstrip())
        return self._connection.execute(statement, parameters)


def _sqlite_fault(code):
    error = sqlite3.OperationalError("injected SQLite failure")
    error.sqlite_errorcode = code
    return error


@pytest.mark.parametrize("failure", [
    "begin_non_busy", "begin_timeout", "begin_busy_with_transaction", "restore_after_busy",
    "restore_after_begin", "body_busy", "body_timeout", "commit_busy", "rollback_failure",
])
def test_only_side_effect_free_contention_maps_to_busy(tmp_path, monkeypatch, failure):
    with _state_and_channel(tmp_path) as (state, channel):
        _make_expired_publication(state, channel)
        _enqueue(state, channel, "pending")
        database = state._database
        connection = database._require_connection()
        before = [tuple(row) for row in _rows(connection)]
        steps = []

        def inject(inner, statement):
            if statement == "BEGIN IMMEDIATE":
                if failure == "begin_non_busy":
                    raise _sqlite_fault(sqlite3.SQLITE_READONLY)
                if failure == "begin_timeout":
                    raise TimeoutError("unrelated timeout")
                if failure == "begin_busy_with_transaction":
                    inner.execute(statement)
                    raise _sqlite_fault(sqlite3.SQLITE_BUSY)
                if failure == "restore_after_busy":
                    raise _sqlite_fault(sqlite3.SQLITE_BUSY)
            if statement == "PRAGMA busy_timeout = 5000" and (
                failure == "restore_after_busy" or (failure == "restore_after_begin" and inner.in_transaction)
            ):
                steps.append("restore_failed")
                raise _sqlite_fault(sqlite3.SQLITE_BUSY)
            if statement.startswith("SELECT o.* FROM response_outbox o"):
                if failure in {"body_busy", "rollback_failure"}:
                    raise _sqlite_fault(sqlite3.SQLITE_BUSY)
                if failure == "body_timeout":
                    raise TimeoutError("after expiry writes")
            if statement == "COMMIT" and failure == "commit_busy":
                raise _sqlite_fault(sqlite3.SQLITE_BUSY)
            if statement == "ROLLBACK":
                steps.append("rollback_attempted")
                if failure == "rollback_failure":
                    raise _sqlite_fault(sqlite3.SQLITE_IOERR)

        with monkeypatch.context() as local:
            local.setattr(database, "_connection", _ConnectionProbe(connection, inject))
            _assert_unknown_failure(_dispatch_claim(channel))

        assert connection.in_transaction is (failure == "rollback_failure")
        if connection.in_transaction:
            connection.execute("ROLLBACK")  # Test-only fault cleanup.
        assert [tuple(row) for row in _rows(connection)] == before
        if failure in {"restore_after_begin", "restore_after_busy"}:
            assert "restore_failed" in steps
        if failure in {"begin_busy_with_transaction", "restore_after_begin", "body_busy", "body_timeout",
                       "commit_busy", "rollback_failure"}:
            assert "rollback_attempted" in steps


def test_existing_owner_transaction_is_not_rolled_back_or_reported_busy(tmp_path):
    with _state_and_channel(tmp_path) as (state, channel):
        with state._database.transaction() as connection:
            _assert_unknown_failure(_dispatch_claim(channel))
            assert connection.in_transaction
            assert connection.execute("PRAGMA busy_timeout").fetchone()[0] == 5000


def test_post_lease_timeout_is_not_an_admission_failure(tmp_path, monkeypatch):
    with _state_and_channel(tmp_path) as (state, channel):
        response_id = _enqueue(state, channel, "pending")

        def fail_after_outbox_lease(**_kwargs):
            raise TimeoutError("outbound intent contention after response lease")

        monkeypatch.setattr(channel.application.outbound_messaging, "claim", fail_after_outbox_lease)
        _assert_unknown_failure(_dispatch_claim(channel, {**CLAIM_PAYLOAD, "limit": 2}))
        leased, = _rows(state._database._require_connection())
        assert leased[0] == response_id and leased[1] == "leased" and leased[6] is not None


@pytest.mark.parametrize("phase", ["body", "commit"])
def test_outbound_failure_after_admission_is_not_deferred_as_busy(tmp_path, monkeypatch, phase):
    with _state_and_channel(tmp_path) as (state, channel):
        response_id = _enqueue(state, channel, "pending")
        _enqueue_outbound(state)
        database = state._database
        connection = database._require_connection()
        before = [tuple(row) for row in _outbound_rows(connection)]
        outbound_write = False

        def inject(_inner, statement):
            nonlocal outbound_write
            if statement.startswith("UPDATE outbound_intents"):
                outbound_write = True
                if phase == "body":
                    raise sqlite_database.SQLiteTransactionAdmissionBusy("injected after BEGIN")
            if phase == "commit" and outbound_write and statement == "COMMIT":
                raise _sqlite_fault(sqlite3.SQLITE_BUSY)

        with monkeypatch.context() as local:
            local.setattr(database, "_connection", _ConnectionProbe(connection, inject))
            _assert_unknown_failure(_dispatch_claim(channel, {**CLAIM_PAYLOAD, "limit": 2}))

        assert outbound_write and not connection.in_transaction
        assert [tuple(row) for row in _outbound_rows(connection)] == before
        leased, = _rows(connection)
        assert leased[0] == response_id and leased[1] == "leased" and leased[6] is not None


def test_in_memory_outbox_keeps_legacy_claim_interface(tmp_path):
    repository = InMemoryResponseOutboxRepository()
    with _state_and_channel(tmp_path, repository) as (state, channel):
        response_id = _enqueue(state, channel, "memory", repository)
        frame = _dispatch_claim(channel)
        assert frame["type"] == "result"
        delivery, = frame["payload"]["deliveries"]
        assert delivery["response_id"] == response_id


def test_only_wire_response_claim_uses_the_internal_admission_budget(tmp_path, monkeypatch):
    with _state_and_channel(tmp_path) as (state, channel):
        calls = []
        outbound_calls = []
        bounded = state.response_outbox.claim_with_admission_timeout
        outbound = state.outbound_intents.claim

        def record(*, admission_timeout_seconds, **scope):
            calls.append(admission_timeout_seconds)
            return bounded(admission_timeout_seconds=admission_timeout_seconds, **scope)

        def record_outbound(**scope):
            outbound_calls.append(scope.get("admission_timeout_seconds"))
            return outbound(**scope)

        monkeypatch.setattr(state.response_outbox, "claim_with_admission_timeout", record)
        monkeypatch.setattr(state.outbound_intents, "claim", record_outbound)
        assert _dispatch_claim(channel)["type"] == "result"
        assert _dispatch_claim(channel, {**CLAIM_PAYLOAD, "admission_timeout_seconds": 9})["code"] == "framework.request_invalid"
        assert channel.handle("framework.history.messages", {
            "workspace_id": WORKSPACE, "account_id": "b" * 64, "conversation_id": "b" * 64,
        })["messages"] == []
        runtime = channel.application.runtime
        assert runtime.claim_responses(adapter="yichen_framework", instance_id=WORKSPACE, consumer_id="pdi",
                                       framework_route=PDI_ROUTE, framework_host_device_id="c" * 32) == ()
        assert runtime.claim_responses(adapter="onebot", instance_id="qq-fixture", consumer_id="qq") == ()
        assert calls == [0.25]
        assert outbound_calls == [0.25, None]


def test_admission_shares_one_budget_and_restores_original_timeout_before_body(tmp_path, monkeypatch):
    with _state_and_channel(tmp_path) as (state, _channel):
        database = state._database
        connection = database._require_connection()
        lock = database._lock
        clock = SimpleNamespace(now=100.0)
        begin_timeouts = []

        class DelayedLock:
            def acquire(self, *, timeout):
                assert timeout == pytest.approx(0.25)
                acquired = lock.acquire(timeout=timeout)
                clock.now += 0.20
                return acquired

            def release(self):
                lock.release()

        def inspect_timeout(inner, statement):
            if statement == "BEGIN IMMEDIATE":
                begin_timeouts.append(inner.execute("PRAGMA busy_timeout").fetchone()[0])

        with monkeypatch.context() as local:
            local.setattr(sqlite_database, "time", SimpleNamespace(monotonic=lambda: clock.now))
            local.setattr(database, "_lock", DelayedLock())
            local.setattr(database, "_connection", _ConnectionProbe(connection, inspect_timeout))
            with database.transaction(admission_timeout_seconds=0.25) as admitted:
                assert admitted.execute("PRAGMA busy_timeout").fetchone()[0] == 5000
                clock.now += 2
            assert len(begin_timeouts) == 1 and 0 <= begin_timeouts[0] <= 50
            assert not connection.in_transaction

            # The pre-existing opt-in processing timeout still covers the body.
            with pytest.raises(TimeoutError, match="processing timed out"):
                with database.transaction(timeout_seconds=0.25):
                    clock.now += 2
            assert connection.execute("PRAGMA busy_timeout").fetchone()[0] == 5000


if __name__ == "__main__" and len(sys.argv) == 4 and sys.argv[1] == "--fixture":
    _serve_fixture(Path(sys.argv[2]), sys.argv[3])
