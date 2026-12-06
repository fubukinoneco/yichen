from __future__ import annotations

from contextlib import closing
from http.client import HTTPConnection
import json
import shutil
import subprocess
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

from core.beichen_hub import native_frontend


@pytest.fixture
def frontend(tmp_path):
    application = SimpleNamespace(
        project_root=tmp_path,
        available_model_routes=lambda: [],
        activate_model_routes=Mock(),
        model_role_settings=object(),
        health=lambda: {"status": "healthy"},
    )
    instance = native_frontend.NativePseudoFrontend(
        application, port=0, access_token="lifecycle-test-token"
    )
    yield instance
    instance.stop()


def server_on(port: int) -> Mock:
    server = Mock()
    server.server_address = ("127.0.0.1", port)
    return server


@pytest.mark.parametrize("port", [5060, 5061, 6000, 6667, 10080])
def test_explicit_browser_blocked_port_is_rejected_without_binding(
    frontend, monkeypatch, port
):
    factory = Mock()
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", factory)
    frontend.port = port

    with pytest.raises(ValueError, match="browser_port_blocked"):
        frontend.start()

    factory.assert_not_called()
    assert frontend.port == port
    assert frontend._server is None
    assert frontend._thread is None


def test_ephemeral_binding_releases_blocked_ports_before_publishing(frontend, monkeypatch):
    rejected = [server_on(port) for port in (5060, 6667, 10080)]
    accepted = server_on(49152)
    factory = Mock(side_effect=[*rejected, accepted])
    thread = Mock()
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", factory)
    monkeypatch.setattr(native_frontend.threading, "Thread", Mock(return_value=thread))

    frontend.start()
    frontend.start()

    assert factory.call_count == 4
    assert all(call.args[0] == ("127.0.0.1", 0) for call in factory.call_args_list)
    for server in rejected:
        server.server_close.assert_called_once_with()
        server.serve_forever.assert_not_called()
    accepted.server_close.assert_not_called()
    thread.start.assert_called_once_with()
    assert frontend.port == 49152
    assert frontend._server is accepted
    assert frontend._thread is thread


def test_repeated_blocked_ephemeral_ports_fail_without_poisoning_start(frontend, monkeypatch):
    rejected = [server_on(5060) for _ in range(native_frontend._BROWSER_PORT_BIND_ATTEMPTS)]
    factory = Mock(side_effect=rejected)
    thread_factory = Mock()
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", factory)
    monkeypatch.setattr(native_frontend.threading, "Thread", thread_factory)

    with pytest.raises(OSError, match="browser_port_unavailable"):
        frontend.start()

    assert factory.call_count == native_frontend._BROWSER_PORT_BIND_ATTEMPTS
    for server in rejected:
        server.server_close.assert_called_once_with()
    thread_factory.assert_not_called()
    assert frontend.port == 0
    assert frontend._server is None
    assert frontend._thread is None


def test_explicit_allowed_port_is_preserved(frontend, monkeypatch):
    frontend.port = 8765
    server = server_on(8765)
    factory = Mock(return_value=server)
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", factory)
    monkeypatch.setattr(native_frontend.threading, "Thread", Mock())

    frontend.start()

    assert factory.call_count == 1
    assert factory.call_args.args[0] == ("127.0.0.1", 8765)
    assert frontend.port == 8765


def test_bind_failure_is_not_masked_by_port_retries(frontend, monkeypatch):
    failure = OSError("address unavailable")
    factory = Mock(side_effect=failure)
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", factory)

    with pytest.raises(OSError) as caught:
        frontend.start()

    assert caught.value is failure
    factory.assert_called_once()
    assert frontend.port == 0
    assert frontend._server is None
    assert frontend._thread is None


def test_thread_start_failure_closes_socket_and_allows_retry(frontend, monkeypatch):
    failed_server, accepted_server = server_on(49152), server_on(49153)
    factory = Mock(side_effect=[failed_server, accepted_server])
    failed_thread, accepted_thread = Mock(), Mock()
    failed_thread.start.side_effect = RuntimeError("thread unavailable")
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", factory)
    monkeypatch.setattr(
        native_frontend.threading, "Thread", Mock(side_effect=[failed_thread, accepted_thread])
    )

    with pytest.raises(RuntimeError, match="thread unavailable"):
        frontend.start()

    failed_server.server_close.assert_called_once_with()
    assert frontend.port == 0
    assert frontend._server is None
    assert frontend._thread is None
    frontend.start()
    assert frontend.port == 49153
    assert frontend._server is accepted_server


def test_thread_construction_failure_closes_bound_socket(frontend, monkeypatch):
    server = server_on(49152)
    monkeypatch.setattr(native_frontend, "ThreadingHTTPServer", Mock(return_value=server))
    monkeypatch.setattr(native_frontend.threading, "Thread", Mock(side_effect=RuntimeError("thread unavailable")))

    with pytest.raises(RuntimeError, match="thread unavailable"):
        frontend.start()

    server.server_close.assert_called_once_with()
    assert frontend.port == 0
    assert frontend._server is None
    assert frontend._thread is None


def test_bound_frontend_is_fetch_reachable_and_still_requires_its_token(frontend):
    node = shutil.which("node")
    if node is None:
        pytest.skip("Node Fetch is required for browser port compatibility evidence")
    frontend.start()
    result = subprocess.run(
        [
            node, "--input-type=module", "-e",
            "const url = process.argv[1] + '/api/health';"
            "const denied = await fetch(url);"
            "const accepted = await fetch(url, {headers: {'X-Yichen-Embed-Token': process.argv[2]}});"
            "console.log(JSON.stringify({denied: denied.status, accepted: accepted.status,"
            "body: await accepted.json()}));",
            frontend.url, frontend.access_token,
        ],
        check=True, capture_output=True, text=True, timeout=15,
    )

    observed = json.loads(result.stdout)
    assert observed["denied"] == 401
    assert observed["accepted"] == 200
    assert observed["body"]["frontend"] == {"status": "healthy", "url": frontend.url}
    assert frontend.port not in native_frontend._FETCH_BAD_PORTS


@pytest.mark.parametrize("embedded", [True, False])
def test_frontend_liveness_requires_embed_token_and_does_not_read_health(frontend, embedded):
    frontend.embedded = embedded
    frontend.health = Mock(side_effect=AssertionError("must not query frontend health"))
    frontend.application.health = Mock(side_effect=AssertionError("must not advance hub work"))
    frontend.start()

    def get(path, token=None):
        headers = {} if token is None else {"X-Yichen-Embed-Token": token}
        with closing(HTTPConnection("127.0.0.1", frontend.port, timeout=5)) as connection:
            connection.request("GET", path, headers=headers)
            with connection.getresponse() as response:
                return response.status, json.loads(response.read())

    path = "/api/frontend/liveness"
    assert get(path) == (401, {"error": "authentication_required"})
    assert get(path, "wrong-token") == (401, {"error": "authentication_required"})
    assert get(path + "?access_token=" + frontend.access_token)[0] == 401
    assert get(path + "?task=anything", frontend.access_token) == (404, {"error": "not_found"})
    if embedded:
        assert get(path, frontend.access_token) == (200, {"alive": True})
    else:
        assert get(path, frontend.access_token) == (404, {"error": "not_found"})
    frontend.health.assert_not_called()
    frontend.application.health.assert_not_called()
