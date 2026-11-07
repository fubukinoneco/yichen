from __future__ import annotations

import sqlite3
import threading
from types import SimpleNamespace

import pytest

from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError
from core.beichen_hub.xingshi_migration.source import (
    LIBRARY_CHECK_OPERATION, NativeLibraryCaptures, capture_native_library, capture_owned_json,
)

from .test_xingshi_migration_sqlite_capture import _source


def _payload(path) -> dict[str, object]:
    return {
        "operation_id": "a" * 64, "event_id": "evt_" + "b" * 32,
        "run_id": "run_" + "c" * 32, "captured_scope_sha256": "d" * 64,
        "ticket": "e" * 64, "source_kind": "notebook_sqlite", "destination": str(path),
        "maximum_bytes": 4_194_304, "deadline_seconds": 10,
    }


class _NativeChecks:
    def __init__(self, payload, *, reject_at: int | None = None) -> None:
        self.proof = {key: payload[key] for key in (
            "operation_id", "event_id", "run_id", "captured_scope_sha256", "ticket"
        )}
        self.calls = 0
        self.reject_at = reject_at

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        assert parent_request_id == "trusted-native-library-worker"
        assert operation == LIBRARY_CHECK_OPERATION and payload == self.proof
        assert "destination" not in payload and timeout_seconds <= 5
        self.calls += 1
        if self.reject_at == self.calls:
            raise SidecarHostGatewayError("xingshi.migration.scope_changed")
        return {"allowed": True}


def _application(source):
    return SimpleNamespace(xingshi_graph=SimpleNamespace(notebook_v3_repository=SimpleNamespace(database=source)))


def test_fixed_native_rpc_copies_live_owner_and_closes_destination_without_source_lifecycle_effect(tmp_path) -> None:
    source = _source(tmp_path)
    target = tmp_path / "native-owned-fixture-target.sqlite"
    payload = _payload(target)
    gateway = _NativeChecks(payload)
    opened = []

    def destination_factory(path, **kwargs):
        assert path == payload["destination"]
        opened.append(sqlite3.connect(path, **kwargs))
        return opened[-1]

    try:
        result = capture_native_library(application=_application(source), gateway=gateway,
            request_id="trusted-native-library-worker", payload=payload,
            cancelled=threading.Event(), destination_factory=destination_factory)
        assert result["captured"] is True and result["receipt"]["cross_store_atomic"] is False
        assert "destination" not in result and gateway.calls >= 2
        with pytest.raises(sqlite3.ProgrammingError, match="closed"):
            opened[0].execute("SELECT 1")
        with sqlite3.connect(target) as check:
            assert check.execute("SELECT count(*) FROM custom_cognition").fetchone() == (128,)
            assert check.execute("SELECT sql FROM sqlite_schema WHERE name='custom_guard'").fetchone()[0].startswith("CREATE TRIGGER")
        assert source.started and not source._online_backups
        with source.transaction() as connection:
            connection.execute("INSERT INTO custom_cognition VALUES (128, ?, 2)", (b"normal memory continues",))
        assert source.read_one("SELECT count(*) AS count FROM custom_cognition")["count"] == 129
    finally:
        source.stop()


@pytest.mark.parametrize("reject_at", [1, 2])
def test_native_scope_rejection_never_exposes_a_capture_and_closes_any_destination(tmp_path, reject_at) -> None:
    source = _source(tmp_path)
    payload = _payload(tmp_path / "unpublished-target.sqlite")
    opened = []

    def destination_factory(path, **kwargs):
        opened.append(sqlite3.connect(path, **kwargs))
        return opened[-1]

    try:
        with pytest.raises(SidecarHostGatewayError, match="scope_changed"):
            capture_native_library(application=_application(source), gateway=_NativeChecks(payload, reject_at=reject_at),
                request_id="trusted-native-library-worker", payload=payload,
                cancelled=threading.Event(), destination_factory=destination_factory)
        assert len(opened) == (0 if reject_at == 1 else 1)
        for connection in opened:
            with pytest.raises(sqlite3.ProgrammingError, match="closed"):
                connection.execute("SELECT 1")
        with source.transaction() as connection:
            connection.execute("UPDATE custom_cognition SET generation=3")
        assert source.started and not source._online_backups
        assert source.read_one("SELECT min(generation) AS generation FROM custom_cognition")["generation"] == 3
    finally:
        source.stop()


def test_source_port_has_no_arbitrary_owner_or_model_connection_selection(tmp_path) -> None:
    source = _source(tmp_path)
    payload = _payload(tmp_path / "unused.sqlite")
    opened = []
    try:
        with pytest.raises(SidecarHostGatewayError, match="source_unavailable"):
            capture_owned_json(_application(source), "arbitrary_path_or_model_bytes")
        payload["source_kind"] = "arbitrary_database"
        with pytest.raises(ValueError):
            capture_native_library(application=_application(source), gateway=_NativeChecks(payload),
                request_id="trusted-native-library-worker", payload=payload, cancelled=threading.Event(),
                destination_factory=lambda *args, **kwargs: opened.append(args))
        assert opened == [] and source.started
    finally:
        source.stop()


def test_native_async_capture_releases_submit_and_keeps_normal_source_writes(tmp_path) -> None:
    source = _source(tmp_path)
    payload = _payload(tmp_path / "async-owned-target.sqlite")
    entered = threading.Event()
    release = threading.Event()

    class Gateway(_NativeChecks):
        def request(self, **kwargs):
            result = super().request(**kwargs)
            if self.calls == 2:
                entered.set()
                assert release.wait(5)
            return result

    captures = NativeLibraryCaptures()
    gateway = Gateway(payload)
    proof = gateway.proof
    try:
        assert captures.begin(application=_application(source), gateway=gateway,
            request_id="trusted-native-library-worker", payload=payload) == {"accepted": True, "ticket": payload["ticket"]}
        assert entered.wait(5)
        assert captures.status(proof)["state"] == "capturing"
        with source.transaction() as connection:
            connection.execute("INSERT INTO custom_cognition VALUES (128, ?, 2)", (b"normal input during async capture",))
        with pytest.raises(SidecarHostGatewayError, match="capture_unbound"):
            captures.status({**proof, "run_id": "another-run"})
        with pytest.raises(SidecarHostGatewayError, match="capture_already_registered"):
            captures.begin(application=_application(source), gateway=gateway,
                request_id="trusted-native-library-worker", payload=payload)
        another = {**payload, "ticket": "f" * 64}
        with pytest.raises(SidecarHostGatewayError, match="capture_busy"):
            captures.begin(application=_application(source), gateway=_NativeChecks(another),
                request_id="trusted-native-library-worker", payload=another)
        release.set()
        worker = captures._jobs[payload["ticket"]][2]
        worker.join(5)
        assert not worker.is_alive()
        result = captures.status({**proof, "action": "release"})
        assert result["state"] == "captured" and result["result"]["captured"] is True
        with sqlite3.connect(payload["destination"]) as snapshot:
            assert snapshot.execute("SELECT count(*) FROM custom_cognition").fetchone() == (129,)
        with pytest.raises(SidecarHostGatewayError, match="capture_already_registered"):
            captures.begin(application=_application(source), gateway=gateway,
                request_id="trusted-native-library-worker", payload=payload)
        assert source.started and not source._online_backups
    finally:
        release.set()
        captures.close()
        source.stop()
