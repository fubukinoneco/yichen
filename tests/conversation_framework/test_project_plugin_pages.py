from base64 import b64decode
from hashlib import sha256

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework import project_archive_codec as codec
from tests.conversation_framework.test_project_archive_v2 import _bundle, native  # noqa: F401


HTML = b'<!doctype html><button id="count">0</button><script src="js/count.js"></script>'
JS = b'document.querySelector("button").onclick = event => event.target.textContent = "1";'


def _request(host, installed):
    project = host._catalog.state.projects[installed["project_id"]]
    return {"project_id": project.project_id, "expected_revision": project.revision,
            "plugin_id": project.project_plugin.plugin_id}


def test_native_picker_freezes_only_declared_assets_and_commit_consumes_confirmation(native, monkeypatch):
    native.source.write_bytes(codec.encode(codec.navigation("Legacy portfolio", "Sample project material", 1, False), {}))
    directory = native.bound / "Web UI"
    (directory / "js").mkdir(parents=True)
    (directory / "index.HTML").write_bytes(HTML)
    (directory / "js" / "count.js").write_bytes(JS)
    (directory / "unselected.js").write_bytes(b"void 0")
    picked, current = None, True
    calls = []

    def desktop(action, payload, *, timeout):
        calls.append(action)
        assert payload == {} and timeout > 0
        return {"project.pages.current": {"current": current}, "directory.select": {"path": picked}}[action]

    with native.open() as (host, call, install):
        installed = install()
        assert installed["status"] == "imported"
        monkeypatch.setattr(host, "_native_request", desktop)
        request = _request(host, installed)
        first = call("pages.list", request)
        assert first["pages"] == [] and not (host.root / "project-pages").exists()
        assert first["project_revision"] == request["expected_revision"]
        with pytest.raises(FrameworkError, match="native_operation_denied"):
            call("pages.list", request, control_only=True)
        preview = {**request, "pages_revision": first["pages_revision"], "page_id": None,
                   "title": "Counter", "entry": "index.HTML", "assets": ["js/count.js"]}
        assert call("pages.preview", preview) == {"status": "cancelled"}
        with pytest.raises(FrameworkError, match="page_invalid"):
            call("pages.preview", {**preview, "title": "\u9ed8\u8ba4\u8bbe\u7f6e\u9875"})
        picked = str(directory)
        confirmation = call("pages.preview", preview)
        assert confirmation["status"] == "preview"
        assert confirmation["files"] == [
            {"path": "index.HTML", "size_bytes": len(HTML), "sha256": sha256(HTML).hexdigest()},
            {"path": "js/count.js", "size_bytes": len(JS), "sha256": sha256(JS).hexdigest()},
        ]
        args = {**request, "pages_revision": first["pages_revision"], "preview_ref": confirmation["preview_ref"]}
        current = False
        with pytest.raises(FrameworkError, match="management_denied"):
            call("pages.commit", args)
        current = True
        with pytest.raises(FrameworkError, match="page_conflict"):
            call("pages.commit", args)
        assert call("pages.list", request) == first
        confirmation = call("pages.preview", preview)
        args = {**request, "pages_revision": first["pages_revision"], "preview_ref": confirmation["preview_ref"]}
        (directory / "index.HTML").write_bytes(b"<p>Not the user-reviewed content.</p>")
        result = call("pages.commit", args)
        [row] = result["pages"]
        assert row == {"page_id": confirmation["page_id"], "title": "Counter", "entry": "index.HTML",
                       "assets": ["js/count.js"], "revision": row["revision"]}
        resolve = {**request, "page_id": row["page_id"], "page_revision": row["revision"]}
        assert [b64decode(asset["bytes_base64"]) for asset in call("pages.resolve", resolve)["assets"]] == [HTML, JS]
        with pytest.raises(FrameworkError, match="page_conflict"):
            call("pages.commit", args)
        assert calls.count("directory.select") == 3

    with native.open(epoch="restarted") as (host, call, _):
        monkeypatch.setattr(host, "_native_request", desktop)
        assert call("pages.list", request) == result
        removed = call("pages.remove", {**request, "pages_revision": result["pages_revision"], "page_id": row["page_id"]})
        assert removed["pages"] == []
        with pytest.raises(FrameworkError, match="page_conflict"):
            call("pages.resolve", resolve)
        assert (directory / "index.HTML").read_bytes() == b"<p>Not the user-reviewed content.</p>"


def test_page_list_and_render_require_live_exact_project_and_order_revision(native, monkeypatch):
    nav, files = _bundle()
    native.source.write_bytes(codec.encode(nav, files))
    with native.open() as (host, call, install):
        monkeypatch.setattr(host, "_native_request", lambda *args, **kw: {"current": True})
        request = _request(host, install())
        before = call("pages.list", request)
        assert [p["page_id"] for p in before["pages"]] == ["gallery", "desk"]
        args = {**request, "pages_revision": before["pages_revision"], "order": ["desk", "gallery"]}
        after = call("pages.reorder", args)
        assert after["pages"] == before["pages"][::-1] and before["pages_revision"] != after["pages_revision"]
        with pytest.raises(FrameworkError, match="page_conflict"):
            call("pages.reorder", args)
        with pytest.raises(FrameworkError, match="page_conflict"):
            call("pages.list", {**request, "expected_revision": request["expected_revision"] + 1})
        with pytest.raises(FrameworkError, match="page_conflict"):
            call("pages.list", {**request, "plugin_id": "b" * 32})
