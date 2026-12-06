import base64
from hashlib import sha256

import pytest

from core.browser_security.local_document import LocalDocumentError, document_parts, presentation_status
from core.conversation_framework.engineering import EngineeringEffects, EngineeringUnavailable
from core.conversation_framework.engineering_files import inspect_target


def test_only_explicit_same_directory_resources_are_admissible():
    expected = "a" * 64
    parts = document_parts("index.html", expected, [{"name": "app.js"}, {"name": "sheet.css"}])
    assert [part.name for part in parts] == ["index.html", "app.js", "sheet.css"]
    for resources in (
        [{"name": "../secret.js"}], [{"name": "asset.svg"}], [{"name": "a.js"}, {"name": "A.JS"}],
        [{"name": "CON.js"}], [{"name": "module.mjs"}], [{"name": "safe.js", "grant": True}],
    ):
        with pytest.raises(LocalDocumentError):
            document_parts("index.html", expected, resources)
    assert presentation_status({"intent_id": "a" * 32, "status": "unavailable"})["status"] == "unavailable"
    with pytest.raises(LocalDocumentError):
        presentation_status({"intent_id": "file:///private", "status": "opened"})


def test_workbench_capture_reads_only_declared_revision_and_rejects_changed_top(tmp_path):
    from pathlib import Path
    from types import SimpleNamespace
    from core.conversation_framework.engineering_files import ProjectFiles

    root = tmp_path / "project"
    root.mkdir()
    top = root / "index.html"
    html = b"<script src=app.js></script>"
    top.write_bytes(html)
    (root / "app.js").write_bytes(b"document.title='interactive'")
    (root / "neighbor.js").write_bytes(b"not in manifest")
    stat = root.stat()
    checks = []
    files = ProjectFiles(root, root_identity=(stat.st_dev, stat.st_ino), relative=Path(top.name),
                        assert_current=lambda: None, protect=lambda path: checks.append(path.name))
    plan = SimpleNamespace(path=top, target=inspect_target(top))
    args = {"expected_sha256": sha256(html).hexdigest(), "resources": [{"name": "app.js"}]}
    captured = EngineeringEffects._capture_document(files, plan, args)
    assert [item["name"] for item in captured] == ["index.html", "app.js"]
    assert base64.b64decode(captured[0]["bytes_base64"]) == html
    assert "neighbor.js" not in checks
    top.write_bytes(b"different")
    with pytest.raises(EngineeringUnavailable, match="engineering_path_changed"):
        EngineeringEffects._capture_document(files, plan, args)


def test_document_descriptors_stay_hidden_without_native_availability():
    from types import SimpleNamespace

    from core.conversation_framework.engineering_tools import PRESENT_HTML_REF
    from core.yichen_llm_workbench.v2.local_document_transport import _declaration
    from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime

    private = tuple(_declaration()[2])
    refs = ("other-tool", PRESENT_HTML_REF, *private)
    fixture = SimpleNamespace(_host=SimpleNamespace(interactive_tool_refs=lambda: refs), _interactive_tool_filter=None,
        _interactive_framework=SimpleNamespace(native_browser_scope=lambda binding: None))
    assert WorkbenchV2SidecarRuntime._interactive_tool_refs(fixture) == ("other-tool",)
    fixture._interactive_framework.local_document_tools_available = lambda: False
    assert WorkbenchV2SidecarRuntime._interactive_tool_refs(fixture) == ("other-tool",)
    fixture._interactive_framework.local_document_tools_available = lambda: True
    assert WorkbenchV2SidecarRuntime._interactive_tool_refs(fixture) == refs


def test_beichen_private_tool_never_adopts_the_active_parent():
    from types import SimpleNamespace

    from core.beichen_hub.sidecar_application import _SidecarYichenHostBridge
    from core.beichen_hub.sidecar_protocol import SidecarHostGatewayError

    observed = []
    bridge = _SidecarYichenHostBridge(SimpleNamespace(request=lambda **args: observed.append(args) or {"ok": True}))
    bridge.begin("active-other")
    with pytest.raises(SidecarHostGatewayError, match="context_unavailable"):
        bridge.request_local_document_tool("missing-run", "yichen.tools.prepare", {})
    bridge.release("active-other")
    bridge.begin("exact-parent")
    bridge.bind_run("exact-run", "exact-parent")
    bridge.release("exact-parent")
    bridge.begin("active-other")
    assert bridge.request_local_document_tool("exact-run", "yichen.tools.prepare", {}) == {"ok": True}
    assert observed[0]["parent_request_id"] == "exact-parent"
    with pytest.raises(SidecarHostGatewayError, match="context_invalid"):
        bridge.request_local_document_tool("exact-run", "yichen.tools.describe", {})
    assert len(observed) == 1


def test_beichen_unqualified_engineering_provider_does_not_register_present_html():
    from core.beichen_hub.capabilities.engineering.provider import EngineeringCapabilityProvider
    from core.beichen_hub.capabilities.engineering.config import EngineeringConfig

    provider = EngineeringCapabilityProvider(config=EngineeringConfig())
    names = {registration.definition.capability_id for registration in provider.load()}
    assert "engineering.fs.read_text" in names
    assert "engineering.fs.present_html" not in names
