from base64 import b64decode
from hashlib import sha256
import os
from types import SimpleNamespace

import pytest

from core.beichen_hub.capabilities.engineering.config import EngineeringConfig
from core.beichen_hub.capabilities.engineering.local_document import capture_manifest
from core.beichen_hub.capabilities.engineering.scope import EngineeringScopeResolver
from core.beichen_hub.contracts import ControlMode
from core.beichen_hub.errors import HUB_ENGINEERING_PATH_INVALID, HubRuntimeError


@pytest.mark.skipif(os.name != "nt", reason="requires a real Windows verbatim drive root")
def test_capture_three_local_html_parts_under_a_managed_verbatim_root(tmp_path):
    root = tmp_path / "project"
    page = root / "page"
    page.mkdir(parents=True)
    files = {
        "index.html": b'<!doctype html><link rel="stylesheet" href="page.css"><h1>Local preview</h1><img src="logo.png">',
        "page.css": b"h1 { color: teal; }",
        "logo.png": b64decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4////fwAJ+wP9KobjigAAAABJRU5ErkJggg=="),
    }
    for name, data in files.items():
        (page / name).write_bytes(data)

    configured = "\\\\?\\" + str(root)
    resolver = EngineeringScopeResolver(EngineeringConfig(), project_root=configured, workspace_root=configured)
    context = SimpleNamespace(control_mode=ControlMode.WORKSPACE, is_cancelled=lambda: False)
    hashes = {name: sha256(data).hexdigest() for name, data in files.items()}
    arguments = {
        "path": "page/index.html",
        "expected_sha256": hashes["index.html"],
        "resources": [{"name": name, "expected_sha256": hashes[name]} for name in ("page.css", "logo.png")],
    }
    target = resolver.resolve(arguments["path"], context.control_mode)
    assert target.root_kind == "managed" and str(target.path).startswith(configured + "\\")

    with pytest.raises(HubRuntimeError) as denied:
        capture_manifest(resolver, {**arguments, "path": str(target.path)}, context)
    assert denied.value.code == HUB_ENGINEERING_PATH_INVALID

    rows = capture_manifest(resolver, arguments, context)
    assert [(row["name"], row["path"], row["expected_sha256"], row["size_bytes"]) for row in rows] == [
        (name, str(target.path.with_name(name)), hashes[name], len(data)) for name, data in files.items()
    ]
    assert len({row["object_id"] for row in rows}) == 3
    assert len({row["volume"] for row in rows}) == 1 and all(row["volume"] and row["last_write_100ns"] > 0 for row in rows)
