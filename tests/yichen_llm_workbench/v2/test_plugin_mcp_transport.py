from __future__ import annotations

from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
import os
from pathlib import Path
import socket
import ssl
import sys
from tempfile import TemporaryDirectory
from threading import Event, Thread
import time
import unittest
from unittest.mock import patch

if sys.argv[1:] != ["--stdio"]:
    from core.yichen_llm_workbench.v2.plugins.mcp_transport import (
        MCPEndpoint, MCPServiceError, _resolve_public, capture_mcp_program, require_mcp_sdk, run_mcp,
    )


def fixture(*, called=None, can_disconnect=False, echoes=None):
    from mcp.server.mcpserver import MCPServer

    server = MCPServer("yichen-local-fixture")

    @server.tool()
    def echo(text: str) -> str:
        if called is not None:
            called.set()
        if echoes is not None:
            echoes.append(text)
        return f"{text}:{os.environ.get('YICHEN_MCP_CREDENTIAL_SENTINEL', 'not-inherited')}"

    @server.tool()
    async def wait() -> str:
        import anyio

        if called is not None:
            called.set()
        await anyio.sleep(20)
        return "finished"

    @server.tool()
    def disconnect() -> str:
        if can_disconnect:
            os._exit(23)
        raise RuntimeError("fixture disconnected")

    return server


def ready():
    return None


@contextmanager
def http_fixture(*, called=None, app=None, tls=None):
    import uvicorn

    if app is None:
        app = fixture(called=called).streamable_http_app(json_response=True, stateless_http=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        sock.listen(16)
        certfile, keyfile, server_names = tls if tls is not None else (None, None, None)
        config = uvicorn.Config(app, log_level="critical", access_log=False, timeout_graceful_shutdown=1,
                               ssl_certfile=certfile, ssl_keyfile=keyfile)
        if tls is not None:
            config.load()
            config.ssl.set_servername_callback(lambda _, name, __: server_names.append(name))
        server = uvicorn.Server(config)
        thread = Thread(target=lambda: server.run(sockets=[sock]), daemon=True)
        thread.start()
        try:
            end = time.monotonic() + 5
            while not server.started and time.monotonic() < end:
                time.sleep(0.01)
            assert server.started
            yield sock.getsockname()[1]
        finally:
            server.should_exit = True
            thread.join(timeout=4)
            if thread.is_alive():
                server.force_exit = True
                thread.join(timeout=2)
            assert not thread.is_alive()


def local_certificates(root: Path, hostname: str) -> tuple[Path, Path, Path]:
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

    now = datetime.now(UTC)
    ca_key, server_key = (ec.generate_private_key(ec.SECP256R1()) for _ in range(2))
    ca_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "Temporary MCP fixture CA")])
    server_name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, hostname)])

    def certificate(name, key):
        return (x509.CertificateBuilder().subject_name(name).issuer_name(ca_name).public_key(key.public_key())
                .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(hours=1))
                .not_valid_after(now + timedelta(days=1)))

    ca = (certificate(ca_name, ca_key).add_extension(x509.BasicConstraints(ca=True, path_length=0), True)
          .add_extension(x509.KeyUsage(False, False, False, False, False, True, True, False, False), True)
          .add_extension(x509.SubjectKeyIdentifier.from_public_key(ca_key.public_key()), False).sign(ca_key, hashes.SHA256()))
    server = (certificate(server_name, server_key).add_extension(x509.BasicConstraints(ca=False, path_length=None), True)
              .add_extension(x509.SubjectAlternativeName([x509.DNSName(hostname)]), False)
              .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()), False)
              .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), False).sign(ca_key, hashes.SHA256()))
    ca_path, server_path, key_path = (root / name for name in ("ca.pem", "server.pem", "server-key.pem"))
    ca_path.write_bytes(ca.public_bytes(serialization.Encoding.PEM))
    server_path.write_bytes(server.public_bytes(serialization.Encoding.PEM))
    key_path.write_bytes(server_key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                                   serialization.NoEncryption()))
    return ca_path, server_path, key_path


class MCPTransportTest(unittest.TestCase):
    def setUp(self):
        try:
            require_mcp_sdk()
        except MCPServiceError:
            self.skipTest("requires the pinned workbench MCP SDK environment")
        temp = self.enterContext(TemporaryDirectory())
        self.root = Path(temp)

    def transport(self, target, **kwargs):
        return run_mcp(target=target, scratch=self.root, timeout_seconds=8,
                       current=kwargs.pop("current", ready), **kwargs)

    def test_approved_program_receives_no_ambient_credentials_and_does_not_replay(self):
        program = capture_mcp_program(Path(sys.executable), ("-I", "-u", str(Path(__file__).absolute()), "--stdio"))
        called = []
        with patch.dict(os.environ, {"YICHEN_MCP_CREDENTIAL_SENTINEL": "never-inherit-this"}):
            tools = {item.name: item for item in self.transport(program)}
            result = self.transport(program, tool=tools["echo"], arguments={"text": "local"},
                                    before_call=lambda: called.append("echo"))
            self.assertEqual(result.payload, {"result": "local:not-inherited"})
            self.assertFalse(result.is_error)
            with self.assertRaises(Exception):
                self.transport(program, tool=tools["disconnect"], arguments={}, before_call=lambda: called.append("disconnect"))
        self.assertEqual(called, ["echo", "disconnect"])

    def test_real_streamable_http_result_and_revocation(self):
        called = Event()
        with http_fixture(called=called) as port:
            endpoint = MCPEndpoint.parse(f"http://127.0.0.1:{port}/mcp")
            tools = {item.name: item for item in self.transport(endpoint)}
            result = self.transport(endpoint, tool=tools["echo"], arguments={"text": "http"}, before_call=ready)
            self.assertEqual(result.payload["result"].split(":")[0], "http")
            called.clear()

            def cancel_after_effect():
                if called.is_set():
                    raise MCPServiceError("fixture_revoked")

            started = time.monotonic()
            with self.assertRaises(MCPServiceError) as error:
                self.transport(endpoint, tool=tools["wait"], arguments={}, before_call=ready, current=cancel_after_effect)
            self.assertEqual(error.exception.code, "fixture_revoked")
            self.assertTrue(called.is_set())
            self.assertLess(time.monotonic() - started, 4)

    def test_approved_remote_https_uses_pinned_dns_tls_and_rejects_redirects(self):
        import httpx2
        from httpcore2._backends.anyio import AnyIOBackend
        from mcp.server.transport_security import TransportSecuritySettings
        from starlette.responses import RedirectResponse

        host, wrong_host, public_ip = "mcp.fixture.example", "wrong.fixture.example", "93.184.215.14"
        ca, cert, key = local_certificates(self.root, host)
        echoes, requests, routes, names = [], [], [], []
        sdk = fixture(echoes=echoes).streamable_http_app(json_response=True, stateless_http=True,
            transport_security=TransportSecuritySettings(allowed_hosts=[f"{host}:*"]))

        async def app(scope, receive, send):
            if scope["type"] == "http":
                headers = dict(scope["headers"])
                requests.append((scope["path"], headers[b"host"], headers.get(b"authorization")))
                if scope["path"] == "/redirect":
                    await RedirectResponse("/mcp", status_code=307)(scope, receive, send)
                    return
            await sdk(scope, receive, send)

        with http_fixture(app=app, tls=(str(cert), str(key), names)) as port:
            endpoint = MCPEndpoint.parse(f"https://{host}:{port}/mcp")
            original_connect = AnyIOBackend.connect_tcp
            original_resolve = socket.getaddrinfo

            def resolve(name, service, *args, **kwargs):
                if name in {host, wrong_host}:
                    self.assertEqual(service, port)
                    return [(socket.AF_INET, socket.SOCK_STREAM, socket.IPPROTO_TCP, "", (public_ip, port))]
                self.assertEqual(name, "127.0.0.1", "fixture must not resolve an external address")
                return original_resolve(name, service, *args, **kwargs)

            async def connect(backend, address, service, *args):
                self.assertEqual((address, service), (public_ip, port))
                routes.append(address)
                return await original_connect(backend, "127.0.0.1", port, *args)

            def trust_local_fixture(*, trust_env):
                self.assertFalse(trust_env)
                return ssl.create_default_context(cafile=str(ca))

            # Replace only DNS/TCP destinations, not SNI, HTTP Host, TLS validation or the MCP wire.
            with (patch("socket.getaddrinfo", side_effect=resolve), patch.object(AnyIOBackend, "connect_tcp", connect),
                  patch.dict(os.environ, {"HTTPS_PROXY": "http://127.0.0.1:9", "SSL_CERT_FILE": str(ca)})):
                with self.assertRaises(Exception):
                    self.transport(endpoint)
                self.assertEqual(requests, [], "ambient SSL_CERT_FILE must not trust the temporary CA")
                with patch.object(httpx2, "create_ssl_context", side_effect=trust_local_fixture):
                    with self.assertRaises(Exception):
                        self.transport(MCPEndpoint.parse(f"https://{wrong_host}:{port}/mcp"))
                    self.assertEqual(requests, [], "a valid CA must not bypass endpoint hostname validation")
                    tools = {item.name: item for item in self.transport(endpoint)}
                    result = self.transport(endpoint, tool=tools["echo"], arguments={"text": "remote-https"}, before_call=ready)
                    self.assertEqual(result.payload["result"].split(":")[0], "remote-https")
                    self.assertEqual(echoes, ["remote-https"])
                    self.assertTrue(requests)
                    self.assertTrue(all(request == ("/mcp", f"{host}:{port}".encode(), None) for request in requests))
                    requests.clear()
                    with self.assertRaises(Exception):
                        self.transport(MCPEndpoint.parse(f"https://{host}:{port}/redirect"))
                    self.assertEqual(requests, [("/redirect", f"{host}:{port}".encode(), None)])
        self.assertTrue(routes)
        self.assertIn(host, names)
        self.assertIn(wrong_host, names)

    def test_remote_route_is_exact_and_domain_resolution_does_not_bind_private_address(self):
        endpoint = MCPEndpoint.parse("https://mcp.example.com:8443/approved")
        self.assertEqual((endpoint.hostname, endpoint.port, endpoint.literal_ip), ("mcp.example.com", 8443, None))
        self.assertEqual(MCPEndpoint.parse("https://192.168.0.4/mcp").literal_ip, "192.168.0.4")
        for bad in ("http://mcp.example.com/mcp", "https://user:secret@remote.example/mcp", "http://localhost/mcp",
                    "https://169.254.169.254/mcp", "https://mcp.example.com/mcp?token=secret", "https://mcp.example.com/a/../b"):
            with self.subTest(bad=bad), self.assertRaises(MCPServiceError):
                MCPEndpoint.parse(bad)
        with patch("socket.getaddrinfo", return_value=[(None, None, None, None, ("127.0.0.1", 8443))]):
            with self.assertRaises(MCPServiceError):
                _resolve_public(endpoint)


if __name__ == "__main__" and sys.argv[1:] == ["--stdio"]:
    fixture(can_disconnect=True).run("stdio")
elif __name__ == "__main__":
    unittest.main()
