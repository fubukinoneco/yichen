"""Local project-page owner. A page is a frozen response table, never a file grant."""

from __future__ import annotations

from base64 import b64decode, b64encode
from binascii import Error as Base64Error
from hashlib import sha256
import json
from pathlib import Path
import re
from threading import Lock
from time import monotonic
from unicodedata import category, normalize
from uuid import uuid4

from core.yichen_llm_workbench.v2.agent_runtime.contracts import valid_object_id
from core.yichen_llm_workbench.v2.conversations.history import _regular
from core.yichen_llm_workbench.v2.store.store import _atomic_write_bytes, _read_pinned_regular_file

from .contracts import FrameworkError
from .engineering_files import ProjectFiles, pinned_root, safe_parts
from .storage import STORAGE_FAILURES, canonical, digest


BASE = "conversation.framework.project.plugin.pages."
READ_OPERATIONS = frozenset({BASE + "list", BASE + "resolve"})
OPERATIONS = READ_OPERATIONS | {BASE + action for action in ("preview", "commit", "reorder", "remove")}
ARCHIVE_IMPORT = "conversation.framework.project.plugin.archive.import"
ARCHIVE_V2 = "yichen.project-plugin.distribution.v2"

MAX_PAGES = 8
MAX_FILES_PER_PAGE = 24
MAX_PAGE_BYTES = 1024 * 1024
MAX_PROJECT_BYTES = MAX_PAGES * MAX_PAGE_BYTES
_MAX_HTML_BYTES = 256 * 1024
_MAX_TEXT_BYTES = 512 * 1024
_MAX_STORE_BYTES = 4 * ((MAX_PROJECT_BYTES + 2) // 3) + 256 * 1024
_TEXT = {".html", ".css", ".js"}
_IMAGE = {".png", ".jpg", ".jpeg", ".gif", ".webp"}
_ID = re.compile(r"[a-z0-9][a-z0-9_-]{0,47}\Z")
_SEGMENT = re.compile(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,62}\Z")
_SHA = re.compile(r"[0-9a-f]{64}\Z")
_SETTINGS_TITLE = "\u9ed8\u8ba4\u8bbe\u7f6e\u9875"
_SOURCE = "project_plugin_page_source_unavailable"
_INVALID = "project_plugin_page_invalid"
_STALE = "project_plugin_page_conflict"
_UNAVAILABLE = "project_plugin_pages_unavailable"
_DENIED = "project_plugin_management_denied"

# A v2 page may be a portable declaration instead of an author WebUI. Older
# readers show the inert explanation. No URL, root or script comes from the ZIP.
PROJECT_MEDIA_ENTRY = "project-media-v1.html"
PROJECT_MEDIA_DOCUMENT = (
    '<!doctype html><html lang="zh-CN"><meta charset="utf-8">'
    '<meta name="yichen-local-view" content="project-media.v1">'
    '<title>图库管理</title><h1>图库管理</h1>'
    '<p>此版本不支持嵌入图库。请从原工程的「图片管理.bat」打开。</p></html>\n'
).encode("utf-8")


def _project_media_page(page):
    return page["entry"] == PROJECT_MEDIA_ENTRY and page["assets"] == [
        {"path": PROJECT_MEDIA_ENTRY, "sha256": sha256(PROJECT_MEDIA_DOCUMENT).hexdigest()}
    ]


def _project_media_fingerprint(host, actor, project):
    # Follow the directory view's primary grant after a folder change.
    # The fingerprint spelling and digest match project-media 1.1 /api/health.
    directories = host._project_directory_grants(actor, project)
    _require(bool(directories), _DENIED)
    try:
        root = host.directory_authority.resolve_grant(actor, directories[0].grant_ref)
        host._engineering._local(root)
        with pinned_root(root / "image manger"):
            return sha256(str(root.resolve(strict=True) / "image manger").encode("utf-8")).hexdigest()[:16]
    except (FrameworkError, *STORAGE_FAILURES) as error:
        raise FrameworkError(_SOURCE) from error


def _require(condition, code=_INVALID):
    if not condition:
        raise FrameworkError(code)


def _title(value):
    _require(type(value) is str and 1 <= len(value) <= 80 and value == value.strip()
             and normalize("NFC", value) == value and normalize("NFKC", value) != _SETTINGS_TITLE
             and all(not category(char).startswith("C") for char in value))
    return value


def _page_id(value):
    _require(type(value) is str and _ID.fullmatch(value) is not None and value != "default-settings")
    return value


def _path(value):
    _require(type(value) is str and len(value) <= 160 and all(_SEGMENT.fullmatch(part) and not part.endswith(".")
             for part in value.split("/")) and len(value.split("/")) <= 6)
    parts = safe_parts(value)
    _require(not parts.is_absolute() and parts.as_posix() == value)
    suffix = parts.suffix.lower()
    _require(suffix in _TEXT | _IMAGE)
    return suffix


def _bytes(data, suffix):
    limit = _MAX_HTML_BYTES if suffix == ".html" else _MAX_TEXT_BYTES if suffix in _TEXT else MAX_PAGE_BYTES
    _require(type(data) is bytes and len(data) <= limit)
    if suffix in _TEXT:
        _require(b"\0" not in data and (bool(data.strip()) or suffix != ".html"))
        try:
            data.decode("utf-8-sig")
        except UnicodeError as error:
            raise FrameworkError(_INVALID) from error
    elif suffix == ".png":
        _require(data.startswith(b"\x89PNG\r\n\x1a\n"))
    elif suffix in {".jpg", ".jpeg"}:
        _require(data.startswith(b"\xff\xd8\xff"))
    elif suffix == ".gif":
        _require(data[:6] in {b"GIF87a", b"GIF89a"})
    else:
        _require(data[:4] == b"RIFF" and data[8:12] == b"WEBP")


def validate_archive_pages(pages, files):
    """Validate the ordered manifest and its exact ZIP-member subset before any effect."""
    _require(type(pages) is list and len(pages) <= MAX_PAGES and type(files) is dict
             and len(files) <= MAX_PAGES * MAX_FILES_PER_PAGE)
    seen, expected, project_bytes = set(), set(), 0
    for page in pages:
        _require(type(page) is dict and page.keys() == {"page_id", "title", "entry", "assets"})
        page_id, title, entry, assets = (page[k] for k in ("page_id", "title", "entry", "assets"))
        _require(_page_id(page_id) not in seen and _path(entry) == ".html")
        _title(title)
        seen.add(page_id)
        _require(type(assets) is list and 1 <= len(assets) <= MAX_FILES_PER_PAGE)
        names, page_bytes = set(), 0
        for asset in assets:
            _require(type(asset) is dict and asset.keys() == {"path", "sha256"})
            path, pin = asset["path"], asset["sha256"]
            suffix = _path(path)
            _require((path == entry) == (suffix == ".html") and path.casefold() not in names
                     and type(pin) is str and _SHA.fullmatch(pin) is not None)
            names.add(path.casefold())
            member = f"pages/{page_id}/{path}"
            data = files.get(member)
            _bytes(data, suffix)
            page_bytes += len(data)
            _require(page_bytes <= MAX_PAGE_BYTES and sha256(data).hexdigest() == pin)
            expected.add(member)
        _require(f"pages/{page_id}/{entry}" in expected)
        project_bytes += page_bytes
    _require(project_bytes <= MAX_PROJECT_BYTES and files.keys() == expected)


def _scope(actor, project):
    _require(project.owner_id == actor.subject_id and project.workspace_id == actor.workspace_id
             and not project.deleting and not project.logical and project.parent_project_id is None
             and project.project_plugin is not None and project.project_plugin_pending is None, _DENIED)
    return [actor.workspace_id, actor.subject_id, project.project_id, project.project_plugin.plugin_id]


def _scope_ready(host, actor, project):
    scope = _scope(actor, project)
    _require(not any(marker.operation == ARCHIVE_IMPORT and marker.project_id == project.project_id
                     and marker.state != "done" and marker.response
                     and marker.response.get("format") == ARCHIVE_V2
                     and marker.response.get("plugin_id") == scope[3]
                     for marker in host._catalog.state.mutations.values()), _DENIED)
    return scope


def _location(host, scope):
    return host.root / "project-pages" / (digest(["project.plugin.pages.v1", scope]) + ".json")


def _load(host, scope):
    path = _location(host, scope)
    try:
        _regular(path.parent, directory=True)
        raw = _read_pinned_regular_file(path, max_bytes=_MAX_STORE_BYTES)
    except FileNotFoundError:
        return [], {}
    except STORAGE_FAILURES as error:
        raise FrameworkError(_UNAVAILABLE) from error
    try:
        row = json.loads(raw)
        _require(type(row) is dict and row.keys() == {"format", "scope", "pages", "files"}
                 and type(row["format"]) is int and row["format"] == 1
                 and row["scope"] == scope and type(row["files"]) is dict
                 and len(row["files"]) <= MAX_PAGES * MAX_FILES_PER_PAGE and canonical(row) == raw)
        files = {key: b64decode(value, validate=True) for key, value in row["files"].items()}
        validate_archive_pages(row["pages"], files)
        return row["pages"], files
    except (FrameworkError, TypeError, ValueError, Base64Error, RecursionError) as error:
        raise FrameworkError(_UNAVAILABLE) from error


def _save(host, scope, pages, files, current):
    validate_archive_pages(pages, files)
    path = _location(host, scope)
    data = canonical({"format": 1, "scope": scope, "pages": pages,
                      "files": {k: b64encode(v).decode("ascii") for k, v in files.items()}})
    _require(len(data) <= _MAX_STORE_BYTES)
    current()
    try:
        with pinned_root(host.root):
            path.parent.mkdir(mode=0o700, exist_ok=True)
            with pinned_root(path.parent):
                try:
                    _regular(path)
                except FileNotFoundError:
                    pass
                def before_replace(stage, _):
                    if stage.endswith(".before_replace"):
                        current()
                _atomic_write_bytes(path, data, stage="conversation.framework.project_pages",
                                    fault_injector=before_replace)
    except STORAGE_FAILURES as error:
        raise FrameworkError("project_plugin_page_result_unknown") from error


def install_archive_pages(host, actor, project, pages, files, current):
    """Install before publishing the project; identical interrupted staging is idempotent."""
    validate_archive_pages(pages, files)
    if not pages:
        return
    scope = _scope(actor, project)
    with host._guard:
        current()
        previous, old_files = _load(host, scope)
        if previous:
            _require((previous, old_files) == (pages, files), _STALE)
        else:
            _save(host, scope, pages, files, current)


def capture_archive_pages(host, actor, project):
    with host._guard:
        return _load(host, _scope_ready(host, actor, project))


def verify_staged_archive_pages(host, actor, project, pages):
    """Archive recovery may prove a staged receipt without exposing it as a page."""
    with host._guard:
        installed, _ = _load(host, _scope(actor, project))
        return installed == pages


def _retirement_scope(project):
    # A deletion intent has already hidden the live page scope. Its owner and
    # exact plugin ID still locate one private snapshot, never a source path.
    return [project.workspace_id, project.owner_id, project.project_id, project.project_plugin.plugin_id]


def capture_page_retirement(host, project, *, allow_pin=True):
    from .project_private_material import capture_file

    scope = _retirement_scope(project)
    path = _location(host, scope)
    try:
        path.lstat()
    except FileNotFoundError:
        return None  # No page store was allocated for this plugin.
    except OSError:
        return {"state": "retained"}
    if not allow_pin:
        return {"state": "retained"}
    try:
        pages, files = _load(host, scope)
        data = canonical({"format": 1, "scope": scope, "pages": pages,
                          "files": {k: b64encode(v).decode("ascii") for k, v in files.items()}})
    except (FrameworkError, *STORAGE_FAILURES, ValueError):
        return {"state": "retained"}
    return capture_file(path, _MAX_STORE_BYTES, sha256(data).hexdigest())


def retire_page_copy(host, project, proof, current):
    from .project_private_material import retire_file

    return retire_file(_location(host, _retirement_scope(project)), _MAX_STORE_BYTES, proof, current)


def _view(project, pages):
    return {"project_id": project.project_id, "project_revision": project.revision,
            "plugin_id": project.project_plugin.plugin_id, "pages_revision": digest(pages),
            "pages": [{"page_id": page["page_id"], "title": page["title"], "revision": digest(page),
                       **({"local_view": "project-media.v1"} if _project_media_page(page) else {}),
                       "entry": page["entry"], "assets": [part["path"] for part in page["assets"] if part["path"] != page["entry"]]}
                      for page in pages]}


class ProjectPluginPages:
    def __init__(self, host):
        self.host = host
        self._previews = {}
        self._picker = Lock()

    def _project(self, actor, payload):
        _require(valid_object_id(payload["project_id"]) and valid_object_id(payload["plugin_id"])
                 and type(payload["expected_revision"]) is int and 1 <= payload["expected_revision"] <= 2**53 - 1)
        project = self.host._project_plugin_project(actor, payload["project_id"])
        scope = _scope_ready(self.host, actor, project)
        _require(scope[3] == payload["plugin_id"] and project.revision == payload["expected_revision"], _STALE)
        return project, scope

    def _capture(self, current, entry, assets, page_id, title):
        _require(_path(entry) == ".html" and type(assets) is list and len(assets) < MAX_FILES_PER_PAGE)
        paths = [entry, *assets]
        _require(all(_path(path) != ".html" for path in assets) and len({path.casefold() for path in paths}) == len(paths))
        if not self._picker.acquire(blocking=False):
            raise FrameworkError("project_plugin_page_picker_busy")
        try:
            current()
            reply = self.host._native_request("directory.select", {}, timeout=90.0)
            _require(type(reply) is dict and reply.keys() == {"path"}, _SOURCE)
            if reply["path"] is None:
                return None
            current()
            engineering = self.host._engineering
            root, device, inode = engineering.validate_directory_request(reply["path"])
            files, pins, total = {}, [], 0
            for path in paths:
                source = ProjectFiles(root, root_identity=(device, inode), relative=Path(path),
                                      assert_current=lambda: None, protect=engineering._protect)
                limit = min(MAX_PAGE_BYTES - total, _MAX_HTML_BYTES if path == entry else
                            _MAX_TEXT_BYTES if _path(path) in _TEXT else MAX_PAGE_BYTES)
                def read(handle, size):
                    _require(size <= limit)
                    raw = handle.read(size + 1)
                    _require(len(raw) == size, _SOURCE)
                    return raw
                data = source._read(source.path, read)
                total += len(data)
                pins.append({"path": path, "sha256": sha256(data).hexdigest()})
                files[f"pages/{page_id}/{path}"] = data
            page = {"page_id": page_id, "title": title, "entry": entry, "assets": pins}
            validate_archive_pages([page], files)
            return page, files
        except STORAGE_FAILURES as error:
            raise FrameworkError(_SOURCE) from error
        finally:
            self._picker.release()

    def dispatch(self, operation, payload):
        _require(operation in OPERATIONS and type(payload) is dict)
        action = operation[len(BASE):]
        request_sha = digest(payload)
        host = self.host
        actor = host._project_plugin_actor(operation, request_sha)

        def current():
            _require(host._project_plugin_actor(operation, request_sha) is actor
                     and host._native_request("project.pages.current", {}, timeout=10.0) == {"current": True}, _DENIED)

        base = {"project_id", "plugin_id", "expected_revision"}
        fields = {"list": set(), "resolve": {"page_id", "page_revision"},
                  "preview": {"pages_revision", "page_id", "title", "entry", "assets"},
                  "commit": {"pages_revision", "preview_ref"}, "reorder": {"pages_revision", "order"},
                  "remove": {"pages_revision", "page_id"}}
        _require(payload.keys() == base | fields[action])
        with host._guard:
            project, scope = self._project(actor, payload)
            pages, files = _load(host, scope)
            view = _view(project, pages)
            if action == "list":
                current()
                return view
            if action == "resolve":
                page_id = _page_id(payload["page_id"])
                rows = [page for page in pages if page["page_id"] == page_id and digest(page) == payload["page_revision"]]
                _require(len(rows) == 1, _STALE)
                if _project_media_page(rows[0]):
                    fingerprint = _project_media_fingerprint(host, actor, project)
                    current()
                    return {"page_id": page_id, "page_revision": payload["page_revision"],
                            "local_view": "project-media.v1", "root_fingerprint": fingerprint}
                current()
                return {**rows[0], "page_revision": payload["page_revision"],
                        "assets": [{**asset, "bytes_base64": b64encode(files[f"pages/{page_id}/{asset['path']}"]).decode("ascii")}
                                   for asset in rows[0]["assets"]]}
            _require(payload["pages_revision"] == view["pages_revision"], _STALE)
            self._previews = {k: v for k, v in self._previews.items() if v[0] > monotonic() and v[1] is actor}
            by_id = {page["page_id"]: page for page in pages}
            if action == "preview":
                page_id = payload["page_id"]
                _require(page_id is None and len(pages) < MAX_PAGES or
                         type(page_id) is str and page_id in by_id, _STALE)
                if page_id is None:
                    page_id = uuid4().hex
                title = _title(payload["title"])
            elif action == "commit":
                ref = payload["preview_ref"]
                frozen = self._previews.pop(ref, None) if type(ref) is str else None
                _require(frozen is not None and frozen[2:5] == (scope, project.revision, view["pages_revision"]), _STALE)
                page, updated = frozen[5:]
                page_id = page["page_id"]
                if page_id in by_id:
                    pages = [page if row["page_id"] == page_id else row for row in pages]
                else:
                    pages = [*pages, page]
                files = {**{k: v for k, v in files.items() if not k.startswith(f"pages/{page_id}/")}, **updated}
            elif action == "reorder":
                order = payload["order"]
                _require(type(order) is list and len(order) == len(pages)
                         and all(type(page_id) is str for page_id in order) and set(order) == by_id.keys())
                pages = [by_id[page_id] for page_id in order]
            elif action == "remove":
                page_id = _page_id(payload["page_id"])
                _require(page_id in by_id, _STALE)
                pages = [row for row in pages if row["page_id"] != page_id]
                files = {k: v for k, v in files.items() if not k.startswith(f"pages/{page_id}/")}
            if action != "preview":
                _save(host, scope, pages, files, current)
                return _view(project, pages)

        # Do not hold the catalog lock while the user is navigating the dialog.
        frozen = self._capture(current, payload["entry"], payload["assets"], page_id, title)
        if frozen is None:
            return {"status": "cancelled"}
        page, selected = frozen
        with host._guard:
            latest, live_scope = self._project(actor, payload)
            current()
            _require(latest is project and live_scope == scope and digest(_load(host, scope)[0]) == view["pages_revision"], _STALE)
            ref = uuid4().hex
            if len(self._previews) >= 4:
                self._previews.pop(next(iter(self._previews)))
            self._previews[ref] = (monotonic() + 600, actor, scope, project.revision, view["pages_revision"], page, selected)
            return {"status": "preview", "preview_ref": ref, "page_id": page_id, "title": title, "entry": page["entry"],
                    "files": [{**asset, "size_bytes": len(selected[f"pages/{page_id}/{asset['path']}"])}
                              for asset in page["assets"]]}
