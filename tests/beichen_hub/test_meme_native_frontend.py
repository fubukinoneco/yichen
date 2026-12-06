from __future__ import annotations

import base64
from email.message import Message
import io
import json
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import native_frontend
from core.beichen_hub.memes.service import MemeLibraryError


TOKEN = "meme-native-test-token"
PNG_BYTES = b"synthetic-image-bytes-not-decoded-by-http-adapter"


class Library:
    def __init__(self) -> None:
        self.calls: list[tuple] = []
        self.error: str | None = None
        self.mime = "image/png"

    def snapshot(self):
        self.calls.append(("snapshot",))
        if self.error:
            raise MemeLibraryError(self.error, "测试错误")
        return {"revision": 7, "categories": [], "tags": [], "items": [], "command_profile": {}}

    def image_bytes(self, identity, variant):
        self.calls.append(("image", identity, variant))
        return PNG_BYTES, self.mime

    def export_archive(self):
        self.calls.append(("export",))
        return b"synthetic-zip"

    def mutate(self, operation, payload):
        self.calls.append(("mutate", operation, payload))
        if self.error:
            raise MemeLibraryError(self.error, "测试错误")
        return {"revision": 8}

    def import_bytes(self, *args):
        self.calls.append(("import", *args))
        return {"revision": 8, "item": {"id": "m_imported"}, "deduplicated": False}


class Handler:
    def __init__(self, path, *, payload=None, headers=None, peer="127.0.0.1"):
        self.path = path
        self.client_address = (peer, 45678)
        body = json.dumps(payload, ensure_ascii=False).encode() if payload is not None else b""
        self.headers = Message()
        for key, value in {
            "X-Yichen-Embed-Token": TOKEN,
            "Host": "127.0.0.1:8765",
            "Content-Type": "application/json",
            "Content-Length": str(len(body)),
            **(headers or {}),
        }.items():
            self.headers[key] = value
        self.rfile, self.wfile = io.BytesIO(body), io.BytesIO()
        self.status = None
        self.response_headers = {}

    def send_response(self, status):
        self.status = int(status)

    def send_header(self, key, value):
        self.response_headers[key] = value

    def end_headers(self):
        pass

    @property
    def json(self):
        return json.loads(self.wfile.getvalue())


@pytest.fixture
def frontend():
    # Exercise the real dispatcher without constructing or starting the Hub/QQ.
    value = object.__new__(native_frontend.NativePseudoFrontend)
    value.host, value.access_token, value.embedded = "127.0.0.1", TOKEN, False
    value.application = SimpleNamespace(meme_library=Library())
    return value


def request(frontend, path="/api/memes", *, method="GET", **kwargs):
    handler = Handler(path, **kwargs)
    frontend._dispatch(handler, method)
    return handler


def test_snapshot_image_and_export_share_token_local_guard_and_binary_headers(frontend):
    snapshot = request(frontend)
    assert snapshot.status == 200 and snapshot.json["revision"] == 7
    image = request(frontend, "/api/memes/image?id=m_1")
    assert image.status == 200 and image.wfile.getvalue() == PNG_BYTES
    assert frontend.application.meme_library.calls[-1] == ("image", "m_1", "small")
    assert image.response_headers["Content-Type"] == "image/png"
    assert image.response_headers["Cache-Control"] == "no-store"
    assert image.response_headers["X-Content-Type-Options"] == "nosniff"
    assert image.response_headers["Cross-Origin-Resource-Policy"] == "same-origin"
    original = request(frontend, "/api/memes/image?id=m_1&variant=original")
    assert original.status == 200
    assert frontend.application.meme_library.calls[-1] == ("image", "m_1", "original")
    exported = request(frontend, "/api/memes/export")
    assert exported.status == 200 and exported.wfile.getvalue() == b"synthetic-zip"
    assert exported.response_headers["Content-Disposition"] == 'attachment; filename="beichen-meme-library.zip"'
    page = Handler("/hub")
    frontend._html(page, "<p>synthetic page</p>")
    assert "img-src 'self' data: blob:;" in page.response_headers["Content-Security-Policy"]
    assert "connect-src 'self';" in page.response_headers["Content-Security-Policy"]


@pytest.mark.parametrize("path", ["/api/memes", "/api/memes/image?id=m_1", "/api/memes/export"])
@pytest.mark.parametrize("headers,peer,host,status", [
    ({"X-Yichen-Embed-Token": "wrong"}, "127.0.0.1", "127.0.0.1", 401),
    ({"X-Yichen-Embed-Token": ""}, "127.0.0.1", "127.0.0.1", 401),
    ({"Forwarded": "for=remote", "X-Yichen-Role": "admin"}, "127.0.0.1", "127.0.0.1", 403),
    ({"X-Forwarded-For": "192.0.2.1"}, "127.0.0.1", "127.0.0.1", 403),
    ({}, "192.0.2.1", "127.0.0.1", 403),
    ({}, "127.0.0.1", "0.0.0.0", 403),
])
def test_remote_admin_and_proxies_never_read_library(frontend, path, headers, peer, host, status):
    frontend.host = host
    denied = request(frontend, path, headers=headers, peer=peer)
    assert denied.status == status
    assert frontend.application.meme_library.calls == []


@pytest.mark.parametrize("headers,status", [
    ({"X-Yichen-Embed-Token": "wrong"}, 401),
    ({"Content-Type": "text/plain"}, 415),
    ({"Origin": "https://foreign.invalid"}, 403),
    ({"Sec-Fetch-Site": "cross-site"}, 403),
    ({"Forwarded": "for=remote"}, 403),
    ({"X-Forwarded-For": "192.0.2.1", "X-Yichen-Role": "admin"}, 403),
])
@pytest.mark.parametrize("path", ["/api/memes/mutate", "/api/memes/import"])
def test_meme_writes_keep_existing_json_origin_and_local_boundary(frontend, path, headers, status):
    denied = request(frontend, path, method="POST", payload={}, headers=headers)
    assert denied.status == status
    assert frontend.application.meme_library.calls == []


@pytest.mark.parametrize("path", [
    "/api/memes?host_path=C:/private", "/api/memes/export?path=C:/private",
    "/api/memes/image", "/api/memes/image?id=m_1&id=m_2",
    "/api/memes/image?id=m_1&variant=small&variant=original",
    "/api/memes/image?id=m_1&variant=other", "/api/memes/image?id=",
    "/api/memes/image?id=m_1&access_token=" + TOKEN,
    "/api/memes/image?id=m_1&host_path=C:/private",
])
def test_media_read_adapter_rejects_duplicate_unknown_and_path_parameters(frontend, path):
    result = request(frontend, path)
    assert result.status == 400
    assert frontend.application.meme_library.calls == []


def test_token_in_image_url_cannot_authenticate(frontend):
    denied = request(frontend, "/api/memes/image?id=m_1&access_token=" + TOKEN,
                     headers={"X-Yichen-Embed-Token": ""})
    assert denied.status == 401 and frontend.application.meme_library.calls == []


def test_mime_cannot_turn_authorized_image_into_active_document(frontend):
    frontend.application.meme_library.mime = "text/html"
    assert request(frontend, "/api/memes/image?id=m_1").status == 400


def test_mutations_pass_exact_revision_and_controlled_ids_to_one_owner(frontend):
    profile = {"prefix": "/贴图", "category": "类", "tags": "签", "id": "号", "separator": ";"}
    payload = {"operation": "command.update", "profile": profile, "expected_revision": 7}
    result = request(frontend, "/api/memes/mutate", method="POST", payload=payload)
    assert result.status == 200
    assert frontend.application.meme_library.calls == [("mutate", "command.update", {"profile": profile, "expected_revision": 7})]
    tags = [f"t_{index}" for index in range(12)]
    payload = {"operation": "item.update", "ids": ["m_1", "m_2"], "tag_ids": tags, "expected_revision": 7}
    result = request(frontend, "/api/memes/mutate", method="POST", payload=payload)
    assert result.status == 200
    assert frontend.application.meme_library.calls[-1][2]["tag_ids"] == tags


@pytest.mark.parametrize("payload", [
    {"operation": "shell", "expected_revision": 7},
    {"operation": "item.update", "id": "m_1", "ids": ["m_2"], "expected_revision": 7},
    {"operation": "item.delete", "ids": ["m_1"], "confirm": True, "actor": "admin", "expected_revision": 7},
    {"operation": "category.create", "name": "测试", "host_path": "C:/private", "expected_revision": 7},
    {"operation": "tag.delete", "id": "t_1"},
    {"operation": "item.update", "id": ["m_1"], "enabled": True, "expected_revision": 7},
    {"operation": "item.update", "ids": [], "enabled": True, "expected_revision": 7},
    {"operation": "item.update", "ids": ["m_1"], "tag_ids": "t_1", "expected_revision": 7},
    {"operation": "item.update", "ids": ["m_1"], "enabled": "false", "expected_revision": 7},
    {"operation": "item.update", "ids": ["m_1"], "expected_revision": 7},
    {"operation": "category.update", "id": "c_1", "expected_revision": 7},
    {"operation": "category.create", "expected_revision": 7},
    {"operation": "tag.merge", "id": "t_1", "expected_revision": 7},
    {"operation": "command.update", "profile": [], "expected_revision": 7},
    {"operation": "item.trash", "ids": ["m_1"], "expected_revision": True},
])
def test_mutation_adapter_does_not_accept_authority_or_ambiguous_fields(frontend, payload):
    assert request(frontend, "/api/memes/mutate", method="POST", payload=payload).status == 400
    assert frontend.application.meme_library.calls == []


def import_payload(**changes):
    return {"name": "test.png", "category_id": "c_1", "tag_ids": [f"t_{i}" for i in range(12)],
            "data_base64": base64.b64encode(PNG_BYTES).decode(), "expected_revision": 7, **changes}


def test_import_only_transports_complete_selected_bytes_and_existing_tag_ids(frontend):
    result = request(frontend, "/api/memes/import", method="POST", payload=import_payload())
    assert result.status == 200
    assert frontend.application.meme_library.calls == [("import", PNG_BYTES, "test.png", "c_1", [f"t_{i}" for i in range(12)], 7)]
    frontend.application.meme_library.calls.clear()
    for changes in [{"host_path": "C:/private"}, {"data_base64": "?"}, {"data_base64": ""},
                    {"category_id": []}, {"tag_ids": "t_1"}, {"expected_revision": True}]:
        assert request(frontend, "/api/memes/import", method="POST", payload=import_payload(**changes)).status == 400
    assert frontend.application.meme_library.calls == []


def test_import_rejects_oversize_before_decoding_and_before_reading_oversize_body(frontend, monkeypatch):
    def forbidden(*args, **kwargs):
        raise AssertionError("oversize input reached the base64 decoder")

    monkeypatch.setattr(native_frontend.base64, "b64decode", forbidden)
    encoded = "A" * (4 * ((10 * 1024 * 1024 + 2) // 3) + 1)
    result = request(frontend, "/api/memes/import", method="POST", payload=import_payload(data_base64=encoded))
    assert result.status == 400 and result.json["error"] == "image_too_large"
    result = request(frontend, "/api/memes/import", method="POST", payload={},
                     headers={"Content-Length": str(14 * 1024 * 1024 + 1)})
    assert result.status == 400
    assert frontend.application.meme_library.calls == []


@pytest.mark.parametrize("code,status", [
    ("revision_conflict", 409), ("name_exists", 409), ("category_in_use", 409),
    ("tag_in_use", 409), ("not_found", 404), ("unknown_tag", 400),
])
def test_library_failures_keep_actionable_error_codes(frontend, code, status):
    frontend.application.meme_library.error = code
    result = request(frontend)
    assert result.status == status and result.json == {"error": code, "message": "测试错误"}


def test_library_bundle_and_existing_channel_owners_are_connected():
    root = Path(native_frontend.__file__).with_name("native_ui")
    page = native_frontend._load_page_template()
    assert "async function loadMemeLibraryV3" in page and ".memeWorkspace" in page
    assert '["persona-memes", "表情包库", 3]' in page
    assert 'if (v3View === "persona-memes") return loadMemeLibraryV3();' in page
    library = (root / "memes.js").read_text(encoding="utf-8")
    assert "localStorage" not in library and "sessionStorage" not in library
    assert 'headers["X-Yichen-Embed-Token"] = accessToken' in library
    assert "URL.createObjectURL" in library and "URL.revokeObjectURL" in library
    framework = (root / "external.js").read_text(encoding="utf-8")
    qq = (root / "qq.js").read_text(encoding="utf-8")
    assert 'settings.meme_enabled !== false' in framework
    assert 'confirmed.meme_enabled !== candidate.meme_enabled' in framework
    assert 'reply.meme_enabled !== false' in qq
    assert 'meme_enabled: byId("qqMemeEnabled").checked' in qq
