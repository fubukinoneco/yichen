"""Use a synthetic Windows child to prove the listener ownership primitive, not browser policy."""

from __future__ import annotations

import base64
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
import socket
import subprocess
import sys
from threading import Event, Thread

import pytest


def _demo():
    record = sys.stdin.buffer.readline().rstrip(b"\n")
    listener = socket.fromshare(base64.b64decode(record, validate=True))
    stopped = Event()
    count = 0

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_args):
            pass

        def do_GET(self):
            nonlocal count
            if self.path not in ("/", "/increment"):
                self.send_error(404)
                return
            if self.path == "/increment":
                count += 1
            html = f'<output>{count}</output><a href="/increment">Add one</a>'.encode("ascii")
            self.send_response(200)
            self.send_header("Content-Type", "text/html")
            self.send_header("Content-Length", str(len(html)))
            self.end_headers()
            self.wfile.write(html)

    def wait_for_owner():
        sys.stdin.buffer.read(1)
        stopped.set()

    with HTTPServer(listener.getsockname(), Handler, bind_and_activate=False) as server:
        server.socket.close()
        server.socket = listener
        server.timeout = 0.1
        Thread(target=wait_for_owner, daemon=True).start()
        while not stopped.is_set():
            server.handle_request()


def _reserve():
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
    listener.bind(("127.0.0.1", 0))
    listener.listen(4)
    return listener


@contextmanager
def _start_demo(listener):
    child = subprocess.Popen([sys.executable, "-B", str(Path(__file__).resolve()), "--toy-preview-child"],
        stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        child.stdin.write(base64.b64encode(listener.share(child.pid)) + b"\n")
        child.stdin.flush()
        yield child
    finally:
        child.stdin.close()
        try:
            child.wait(timeout=4)
        except subprocess.TimeoutExpired:
            child.kill()
            child.wait(timeout=4)
            pytest.fail("the isolated toy child did not close with its owner pipe")


@pytest.mark.skipif(sys.platform != "win32", reason="uses Windows duplicate socket and exclusive listener")
def test_owned_project_demo_listener_cannot_be_rebound_or_reused_after_revocation():
    owner = ("test-person", "test-workspace", "test-project", "test-session", "generation-1")
    with _reserve() as listener:
        address, port = listener.getsockname()
        active = True

        def fetch(child, grant, path):
            if not active or grant != owner or child.poll() is not None:
                raise PermissionError("fixture_preview_unavailable")
            connection = HTTPConnection(address, port, timeout=3)
            try:
                connection.request("GET", path)
                response = connection.getresponse()
                assert response.status == 200
                return response.read()
            finally:
                connection.close()

        with _start_demo(listener) as child:
            assert b"<output>0</output>" in fetch(child, owner, "/")
            assert b"<output>1</output>" in fetch(child, owner, "/increment")
            assert b"<output>1</output>" in fetch(child, owner, "/")
            for index in range(len(owner)):
                foreign = (*owner[:index], "not-the-owner", *owner[index + 1:])
                with pytest.raises(PermissionError, match="fixture_preview_unavailable"):
                    fetch(child, foreign, "/")
            active = False
            with pytest.raises(PermissionError, match="fixture_preview_unavailable"):
                fetch(child, owner, "/")
        assert child.returncode == 0
        active = True
        with pytest.raises(PermissionError, match="fixture_preview_unavailable"):
            fetch(child, owner, "/")
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as other:
            with pytest.raises(OSError):
                other.bind((address, port))


if __name__ == "__main__" and sys.argv[1:] == ["--toy-preview-child"]:
    _demo()
