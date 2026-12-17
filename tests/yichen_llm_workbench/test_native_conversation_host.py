from pathlib import Path
from base64 import b64encode
from hashlib import sha256
from io import BytesIO
import json
from types import SimpleNamespace
from uuid import uuid4
from zipfile import ZipFile

import pytest
from pydantic import ValidationError

from core.conversation_framework import FRAMEWORK_OPERATIONS, FrameworkError
from core.conversation_framework.native_host import NativeConversationHost, NATIVE_CALLBACK, NATIVE_ROUTE
from core.shared.official_cli_wire import OFFICIAL_CLI_PLUGIN_ID
from core.conversation_framework.plugin_delivery import PLUGIN_REPOSITORY_COMMIT, PLUGIN_REPOSITORY_PREVIEW, PLUGIN_REPOSITORY_RECEIPT
from core.yichen_llm_workbench.tool_package import ToolPackageManifest
from core.yichen_llm_workbench.v2.tools.descriptors import canonical_tool_sha256


def uid():
    return uuid4().hex


def request(operation, payload=None, **identity):
    return {"owner_person_id": "local-person", "subject_id": "native-principal", "workspace_id": "local-workspace",
            "identity_epoch": "identity-session", "operation": "conversation.framework." + operation,
            "payload": payload or {}, **identity}


class Gateway:
    def __init__(self, selected):
        self.selected = selected
        self.calls = []

    def request(self, **kwargs):
        self.calls.append(kwargs)
        if kwargs["payload"]["action"] == "attachment.select":
            return {"paths": [str(self.selected)]}
        if kwargs["payload"]["action"] == "browser.close_owned":
            return {"closed": 0}
        return {"path": str(self.selected)}


@pytest.fixture
def host(tmp_path):
    selected = tmp_path / "user-project"
    selected.mkdir()
    gateway = Gateway(selected)
    owner = NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "private"),
                                  model_options=lambda: (), tool_options=lambda: (), gateway=gateway)
    try:
        yield owner, gateway
    finally:
        owner.close()


def dispatch(host, wire):
    with host.invocation(wire) as incoming:
        return host.dispatch(incoming.operation, incoming.payload)


def installed_plugin_rows(host):
    catalog = dispatch(host, request("plugin.list"))
    assert catalog["can_manage"] is True
    rows = {row["plugin_id"]: row for row in catalog["plugins"]}
    assert len(rows) == len(catalog["plugins"])
    launcher = rows.pop(OFFICIAL_CLI_PLUGIN_ID)
    assert launcher["install_source"] == "built_in"
    assert launcher["enabled"] and not launcher["has_page"]
    return list(rows.values())


def test_only_private_native_scope_can_call_and_identity_cannot_switch(host):
    owner, _ = host
    with pytest.raises(FrameworkError, match="actor_denied"):
        owner.dispatch("conversation.framework.session.list", {})
    session = dispatch(owner, request("session.create", {"mutation_id": uid(), "project_id": None,
                                                        "title": "Private local history"}))["session"]
    assert session["session"]["source_workspace_id"] == "local-workspace"
    with pytest.raises(FrameworkError, match="actor_denied"):
        owner.dispatch("conversation.framework.session.list", {})
    for changed in ({"identity_epoch": "old-session"}, {"subject_id": "other-person"}, {"workspace_id": "remote-source"}):
        with pytest.raises(FrameworkError, match="native_identity_changed"):
            dispatch(owner, request("session.list", **changed))
    assert dispatch(owner, request("session.list"))["sessions"][0]["title"] == "Private local history"


def test_native_scope_never_accepts_renderer_permissions_or_arbitrary_host_operations(host):
    owner, _ = host
    with pytest.raises(ValidationError):
        dispatch(owner, {**request("session.list"), "core_admin": True})
    with pytest.raises(FrameworkError, match="native_operation_denied"):
        dispatch(owner, {**request("session.list"), "operation": "beichen.channels.apply"})
    with pytest.raises(FrameworkError, match="request_invalid"):
        dispatch(owner, request("project.create", {"mutation_id": uid(), "title": "Spoof", "directory": "C:/"}))


def test_browser_scope_is_issued_only_from_live_binding_and_deleted_with_its_conversation(host):
    owner, gateway = host
    session = dispatch(owner, request("session.create", {"mutation_id": uid(), "project_id": None,
                                                        "title": "Browser owner"}))["session"]
    conversation_id = session["session"]["conversation_id"]
    with owner.invocation(request("agent.view")):
        binding = owner.issue_binding(session["project_id"], conversation_id)
    scope = owner.native_browser_scope(binding)
    assert scope["conversation_id"] == conversation_id
    assert scope["owner_person_id"] == "local-person"
    with pytest.raises(FrameworkError, match="browser_scope_denied"):
        owner.native_browser_scope(object())
    dispatch(owner, request("session.delete", {"mutation_id": uid(), "project_id": session["project_id"],
        "conversation_id": conversation_id, "expected_revision": session["revision"],
        "expected_owner_epoch": session["owner_epoch"]}))
    cleanup = [call for call in gateway.calls if call["payload"]["action"] == "browser.close_owned"]
    assert len(cleanup) == 1
    assert cleanup[0]["payload"]["payload"] == {"project_id": session["project_id"],
        "conversation_id": conversation_id, "owner_epoch": session["owner_epoch"]}
    with pytest.raises(FrameworkError):
        owner.native_browser_scope(binding)


def test_restart_cleanup_waits_for_native_identity_and_retries_original_owned_scope(tmp_path):
    roots = SimpleNamespace(data_root=tmp_path / "private")
    gateway = Gateway(tmp_path)
    owner = NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (), gateway=gateway)
    session = dispatch(owner, request("session.create", {"mutation_id": uid(), "project_id": None,
                                                        "title": "Pending cleanup"}))["session"]
    original = gateway.request
    def unavailable(**kwargs):
        if kwargs["payload"]["action"] == "browser.close_owned":
            return {"closed": False}
        return original(**kwargs)
    gateway.request = unavailable
    deletion = {"mutation_id": uid(), "project_id": session["project_id"],
                "conversation_id": session["session"]["conversation_id"], "expected_revision": session["revision"],
                "expected_owner_epoch": session["owner_epoch"]}
    lookup = {"operation": "session.delete", "request": deletion}
    try:
        with pytest.raises(FrameworkError):
            dispatch(owner, request("session.delete", deletion))
    finally:
        owner.close()
    gateway.request = original
    gateway.calls.clear()
    restored = NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (), gateway=gateway)
    try:
        assert gateway.calls == []
        catalog = roots.data_root / "conversation_framework" / "directory.json"
        original_bytes = catalog.read_bytes()
        assert dispatch(restored, request("mutation.receipt", lookup)) == {"status": "unknown"}
        plugin_lookup = {"operation": "enable", "request": {"mutation_id": uid(), "plugin_id": "fixture.plugin",
                         "expected_revision": 0, "enabled": True}}
        assert dispatch(restored, request("plugin.mutation.receipt", plugin_lookup)) == {"status": "unknown"}
        assert gateway.calls == [] and catalog.read_bytes() == original_bytes
        assert dispatch(restored, request("session.list"))["sessions"] == []
        assert len(gateway.calls) == 1
        assert gateway.calls[0]["payload"]["action"] == "browser.close_owned"
        assert dispatch(restored, request("mutation.receipt", lookup)) == {"status": "committed",
            "project_id": deletion["project_id"], "conversation_id": deletion["conversation_id"]}
        assert len(gateway.calls) == 1
    finally:
        restored.close()


def test_native_directory_is_selected_by_trusted_callback_and_project_has_separate_grant(host):
    owner, gateway = host
    selection = dispatch(owner, request("project.directory.select", {"request_id": uid()}))
    assert selection["status"] == "selected"
    project = dispatch(owner, request("project.create", {"mutation_id": uid(), "title": "Selected project",
        "directory_selection_ref": selection["directory_selection_ref"]}))["project"]
    assert Path(project["directory_display_path"]) == gateway.selected
    assert len(gateway.calls) == 1
    call = gateway.calls[0]
    assert (call["parent_request_id"], call["operation"]) == (NATIVE_ROUTE, NATIVE_CALLBACK)
    assert call["payload"]["subject_id"] == "native-principal" and call["payload"]["action"] == "directory.select"
    assert call["payload"]["payload"] == {}


def test_plugin_picker_captures_original_bytes_and_only_confirmed_local_scope_changes(tmp_path):
    selected = tmp_path / "source-plugin"
    selected.mkdir()
    package_page = selected / "index.html"
    package_page.write_text(
        '<title>Hidden</title><h1>Captured page</h1><link rel=stylesheet href="page.css">'
        '<img src="logo.png" onerror="unsafe()"><img src="https://example.invalid/leak">'
        '<script>unsafe()</script><meta http-equiv=refresh content="0;url=https://example.invalid">'
        '<a href="https://example.invalid">Link text</a>', encoding="utf-8")
    (selected / "page.css").write_text("h1 { color: teal; }", encoding="utf-8")
    (selected / "logo.png").write_bytes(b"test image bytes")
    (selected / "prompt.txt").write_text("Selected conversation material", encoding="utf-8")
    (selected / "tool.json").write_text("{}", encoding="utf-8")
    (selected / "yichen-plugin.json").write_text(json.dumps({
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "example.plugin", "version": "1",
        "display_name": "Captured plugin", "page": "index.html",
        "files": ["index.html", "page.css", "logo.png", "prompt.txt", "tool.json"],
        "tool_packages": ["tool.json"], "prompt_contributions": [{
            "contribution_id": "note", "slot": "task_context", "material": "prompt.txt",
        }],
    }), encoding="utf-8")
    roots = SimpleNamespace(data_root=tmp_path / "private")
    gateway = Gateway(selected)

    def open_owner():
        return NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (), gateway=gateway)

    owner = open_owner()
    try:
        assert installed_plugin_rows(owner) == []
        with pytest.raises(FrameworkError, match="request_invalid"):
            dispatch(owner, request("plugin.import.preview", {"request_id": uid(), "path": str(selected)}))
        preview = dispatch(owner, request("plugin.import.preview", {"request_id": uid()}))
        assert preview["status"] == "selected" and preview["plugin"]["tool_packages_state"] == "owner_required"
        assert str(selected) not in json.dumps(preview)
        assert len(gateway.calls) == 1 and gateway.calls[0]["payload"]["action"] == "plugin.select-directory"
        assert gateway.calls[0]["payload"]["payload"] == {}
        assert installed_plugin_rows(owner) == []
        package_page.write_text("<h1>Source changed after preview</h1>", encoding="utf-8")

        commit = {"mutation_id": uid(), "preview_id": preview["preview_id"], "expected_revision": preview["revision"]}
        lookup = {"operation": "import.commit", "request": commit}
        objects = roots.data_root / "conversation_plugins" / "objects"
        assert dispatch(owner, request("plugin.mutation.receipt", lookup)) == {"status": "unknown"}
        assert not list(objects.glob("*.json")) and len(gateway.calls) == 1
        installed = dispatch(owner, request("plugin.import.commit", commit))
        assert installed["status"] == "installed" and not installed["plugin"]["enabled"]
        assert dispatch(owner, request("plugin.mutation.receipt", lookup)) == {"status": "committed"}
        with pytest.raises(FrameworkError, match="plugin_mutation_conflict"):
            dispatch(owner, request("plugin.mutation.receipt", {**lookup, "request": {**commit, "preview_id": uid()}}))
        assert dispatch(owner, request("plugin.import.commit", commit)) == installed
        page = dispatch(owner, request("plugin.page", {"plugin_id": "example.plugin",
            "expected_digest": installed["plugin"]["package_digest"]}))["content"]
        assert "Captured page" in page and "Source changed" not in page
        assert "<style>h1 { color: teal; }</style>" in page and "data:image/png;base64," in page
        assert "<script" not in page and "example.invalid" not in page and "onerror" not in page
        assert "default-src 'none'" in page

        enable_request = {"mutation_id": uid(), "plugin_id": "example.plugin", "enabled": True,
                          "expected_revision": installed["revision"]}
        enable_lookup = {"operation": "enable", "request": enable_request}
        assert dispatch(owner, request("plugin.mutation.receipt", enable_lookup)) == {"status": "unknown"}
        assert installed_plugin_rows(owner) == [installed["plugin"]]
        enabled = dispatch(owner, request("plugin.enable", enable_request))
        assert dispatch(owner, request("plugin.mutation.receipt", enable_lookup)) == {"status": "committed"}
        session = dispatch(owner, request("session.create", {"mutation_id": uid(), "project_id": None,
            "title": "Uses plugin"}))["session"]
        scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
        dispatch(owner, request("plugin.selection.update", {**scope, "mutation_id": uid(),
            "expected_revision": 0, "plugin_ids": ["example.plugin"]}))
        with owner.invocation(request("plugin.selection.read", scope)):
            binding = owner.issue_binding(**scope)
        material, _ = binding.read_plugin_material("general")
        assert "Selected conversation material" in material
        assert "tool.json" not in material
        assert binding.tool_refs == () and binding.read_plugin_mcp() is None
        assert binding.read_plugin_material("research") == (None, ())

        owner.close()
        owner = open_owner()
        assert dispatch(owner, request("plugin.mutation.receipt", lookup)) == {"status": "committed"}
        assert dispatch(owner, request("plugin.selection.read", scope))["plugin_ids"] == ["example.plugin"]
        assert enabled["plugin"]["enabled"]
        assert installed_plugin_rows(owner) == [enabled["plugin"]]
        remove_request = {"mutation_id": uid(), "plugin_id": "example.plugin", "expected_revision": enabled["revision"],
                          "confirm_internal_only": True}
        remove_lookup = {"operation": "remove", "request": remove_request}
        with pytest.raises(FrameworkError, match="request_invalid"):
            dispatch(owner, request("plugin.mutation.receipt", {**remove_lookup, "request": {**remove_request,
                             "confirm_internal_only": 1}}))
        assert dispatch(owner, request("plugin.mutation.receipt", remove_lookup)) == {"status": "unknown"}
        assert len(list(objects.glob("*.json"))) == 1
        removed = dispatch(owner, request("plugin.remove", remove_request))
        assert removed["status"] == "removed"
        assert dispatch(owner, request("plugin.mutation.receipt", remove_lookup)) == {"status": "committed"}
        assert dispatch(owner, request("plugin.selection.read", scope))["plugin_ids"] == []
        assert installed_plugin_rows(owner) == []
        assert not list((roots.data_root / "conversation_plugins" / "objects").glob("*.json"))
        assert package_page.read_text(encoding="utf-8") == "<h1>Source changed after preview</h1>"
    finally:
        owner.close()


def test_plugin_tool_package_does_not_adopt_an_existing_module_handler(host):
    owner, gateway = host
    source = Path(__file__).resolve().parents[2] / "tool_packages" / "browser.service" / "manifest.json"
    raw = source.read_bytes()
    copied = ToolPackageManifest.model_validate_json(raw)
    handler = copied.tools[0].handler_ref
    descriptor_ref = "tool-package:" + canonical_tool_sha256(
        [copied.package_id, copied.package_version, copied.package_digest, handler])
    (gateway.selected / "tool.json").write_bytes(raw)
    (gateway.selected / "yichen-plugin.json").write_text(json.dumps({
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "tool-only.plugin", "version": "1",
        "display_name": "ToolPackage only", "files": ["tool.json"], "tool_packages": ["tool.json"],
    }), encoding="utf-8")
    preview = dispatch(owner, request("plugin.import.preview", {"request_id": uid()}))
    installed = dispatch(owner, request("plugin.import.commit", {"mutation_id": uid(), "preview_id": preview["preview_id"],
        "expected_revision": preview["revision"]}))
    assert installed["plugin"]["tool_packages_state"] == "owner_required"
    with pytest.raises(FrameworkError, match="plugin_owner_admission_required"):
        dispatch(owner, request("plugin.enable", {"mutation_id": uid(), "plugin_id": "tool-only.plugin",
            "enabled": True, "expected_revision": installed["revision"]}))
    assert installed_plugin_rows(owner) == [installed["plugin"]]

    session = dispatch(owner, request("session.create", {"mutation_id": uid(), "project_id": None,
        "title": "No tool owner", "permission_mode": "full"}))["session"]
    scope = {"project_id": session["project_id"], "conversation_id": session["session"]["conversation_id"]}
    with pytest.raises(FrameworkError, match="plugin_not_enabled"):
        dispatch(owner, request("plugin.selection.update", {**scope, "mutation_id": uid(),
            "expected_revision": 0, "plugin_ids": ["tool-only.plugin"]}))
    with owner.invocation(request("plugin.selection.read", scope)):
        binding = owner.issue_binding(**scope)
    assert binding.read_plugin_material("general") == (None, ())
    assert binding.read_plugin_mcp() is None
    assert descriptor_ref not in binding.tool_refs
    assert binding.authorize("tool", descriptor_ref, {}) is False
    assert [call["payload"]["action"] for call in gateway.calls] == ["plugin.select-directory"]


def test_repository_plugin_transport_captures_exact_bytes_but_cannot_supply_review_approval(host):
    owner, gateway = host
    archive = BytesIO()
    with ZipFile(archive, "w") as package:
        package.writestr("yichen-plugin.json", json.dumps({
            "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "offline.plugin", "version": "1",
            "display_name": "Offline candidate", "files": ["page.html", "payload.bin"], "page": "page.html",
        }))
        package.writestr("page.html", "<h1>Offline candidate</h1>")
        package.writestr("payload.bin", b"x" * (600 * 1024))
    content = archive.getvalue()
    operation = PLUGIN_REPOSITORY_PREVIEW.removeprefix("conversation.framework.")
    transfer, request_id = uid(), uid()
    start = {"phase": "begin", "transfer_id": transfer, "request_id": request_id, "pending_id": "pending.acquired",
             "plugin_id": "offline.plugin", "version": "1", "zip_sha256": sha256(content).hexdigest(),
             "zip_size": len(content)}

    def send(payload, **identity):
        return dispatch(owner, request(operation, payload, **identity))

    assert PLUGIN_REPOSITORY_PREVIEW not in FRAMEWORK_OPERATIONS
    with pytest.raises(FrameworkError, match="actor_denied"):
        owner.dispatch(PLUGIN_REPOSITORY_PREVIEW, start)
    with pytest.raises(FrameworkError, match="request_invalid"):
        send({**start, "path": "C:/untrusted"})
    assert send(start) == {"transfer_id": transfer, "next_offset": 0}
    with pytest.raises(FrameworkError, match="repository_busy"):
        send({**start, "transfer_id": uid()})
    with pytest.raises(FrameworkError, match="identity_changed"):
        send({"phase": "abort", "transfer_id": transfer}, identity_epoch="changed")
    with pytest.raises(FrameworkError, match="offset_conflict"):
        send({"phase": "append", "transfer_id": transfer, "offset": 1,
              "content_base64": b64encode(content[:8]).decode()})
    for offset in range(0, len(content), 512 * 1024):
        chunk = content[offset:offset + 512 * 1024]
        assert send({"phase": "append", "transfer_id": transfer, "offset": offset,
                     "content_base64": b64encode(chunk).decode()})["next_offset"] == offset + len(chunk)
    result = send({"phase": "finish", "transfer_id": transfer})
    assert result["status"] == "review_required" and result["pending_id"] == start["pending_id"]
    assert result["request_id"] == request_id and result["zip_sha256"] == start["zip_sha256"]
    assert result["plugin"]["plugin_id"] == start["plugin_id"] and not result["plugin"]["enabled"]
    commit = {"mutation_id": uid(), "preview_id": result["candidate_id"], "expected_revision": result["revision"]}
    with pytest.raises(FrameworkError, match="plugin_repository_review_required"):
        dispatch(owner, request("plugin.import.commit", commit))
    with pytest.raises(FrameworkError, match="request_invalid"):
        dispatch(owner, request("plugin.import.commit", {**commit, "review_proof": True}))
    assert installed_plugin_rows(owner) == []
    assert not list(owner._plugins._catalog._objects.glob("*.json")) and gateway.calls == []

    replacement = uid()
    send({**start, "transfer_id": replacement, "zip_size": 8})
    send({"phase": "append", "transfer_id": replacement, "offset": 0, "content_base64": "AAAAAAAAAAA="})
    with pytest.raises(FrameworkError, match="repository_integrity_mismatch"):
        send({"phase": "finish", "transfer_id": replacement})
    assert installed_plugin_rows(owner) == []


def test_repository_plugin_owner_commit_and_receipt_are_private_exact_and_durable(tmp_path):
    roots = SimpleNamespace(data_root=tmp_path / "private")
    gateway = Gateway(tmp_path)
    archive = BytesIO()
    with ZipFile(archive, "w") as package:
        package.writestr("yichen-plugin.json", json.dumps({"schema_id": "yichen.llm_workbench.plugin.v1",
            "plugin_id": "reviewed.plugin", "version": "1", "display_name": "Reviewed", "files": ["page.html"], "page": "page.html"}))
        package.writestr("page.html", "<h1>Frozen</h1>")
    raw = archive.getvalue()
    host = NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (), gateway=gateway)

    def send(operation, payload):
        return dispatch(host, request(operation.removeprefix("conversation.framework."), payload))

    transfer = uid()
    try:
        send(PLUGIN_REPOSITORY_PREVIEW, {"phase": "begin", "transfer_id": transfer, "request_id": uid(),
            "pending_id": "pending.reviewed", "plugin_id": "reviewed.plugin", "version": "1",
            "zip_sha256": sha256(raw).hexdigest(), "zip_size": len(raw)})
        send(PLUGIN_REPOSITORY_PREVIEW, {"phase": "append", "transfer_id": transfer, "offset": 0,
            "content_base64": b64encode(raw).decode()})
        candidate = send(PLUGIN_REPOSITORY_PREVIEW, {"phase": "finish", "transfer_id": transfer})
        binding = {"pending_id": candidate["pending_id"], "package_kind": "conversation_plugin", "package_id": "reviewed.plugin",
            "version": "1", "zip_sha256": candidate["zip_sha256"], "owner_content_sha256": candidate["plugin"]["package_digest"],
            "handbook_ref": "handbooks/conversation_plugin_install.md", "members": candidate["members"]}
        fingerprint = sha256(json.dumps(binding, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        proof = {"delivery_id": uid(), "review_id": "modstore-review:trusted-host-fixture", "pending_id": candidate["pending_id"],
            "zip_sha256": candidate["zip_sha256"], "candidate_id": candidate["candidate_id"], "binding_sha256": fingerprint,
            "package_digest": candidate["plugin"]["package_digest"], "members": candidate["members"]}
        assert PLUGIN_REPOSITORY_COMMIT not in FRAMEWORK_OPERATIONS and PLUGIN_REPOSITORY_RECEIPT not in FRAMEWORK_OPERATIONS
        with pytest.raises(FrameworkError, match="capture_unavailable"):
            send(PLUGIN_REPOSITORY_COMMIT, {**proof, "members": candidate["members"][:1]})
        assert send(PLUGIN_REPOSITORY_RECEIPT, {"delivery_id": proof["delivery_id"]}) == {"receipt": None}
        receipt = send(PLUGIN_REPOSITORY_COMMIT, proof)
        assert not receipt["active"] and receipt["owner_record_ref"] == "reviewed.plugin"
        assert send(PLUGIN_REPOSITORY_COMMIT, proof) == receipt
        with pytest.raises(FrameworkError, match="delivery_conflict"):
            send(PLUGIN_REPOSITORY_COMMIT, {**proof, "binding_sha256": "4" * 64})
    finally:
        host.close()
    host = NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (), gateway=gateway)
    try:
        assert send(PLUGIN_REPOSITORY_RECEIPT, {"delivery_id": proof["delivery_id"]}) == {"receipt": receipt}
        [reviewed] = installed_plugin_rows(host)
        assert reviewed["plugin_id"] == receipt["owner_record_ref"]
        assert reviewed["package_digest"] == candidate["plugin"]["package_digest"]
        assert reviewed["install_source"] == "reviewed_archive"
        assert not reviewed["enabled"]
    finally:
        host.close()


def test_bound_actor_survives_view_request_end_but_not_authority_close(host):
    owner, _ = host
    with owner.invocation(request("session.create", {"mutation_id": uid(), "project_id": None, "title": "Persistent"})) as incoming:
        session = owner.dispatch(incoming.operation, incoming.payload)["session"]
        binding = owner.issue_binding(session["project_id"], session["session"]["conversation_id"])
    assert owner.validate_binding(binding)
    owner.close()
    assert not owner.validate_binding(binding)


@pytest.mark.parametrize("large", [False, True])
def test_native_attachment_selection_copy_reference_and_removal_do_not_delete_original(host, tmp_path, large):
    owner, gateway = host
    original = tmp_path / "original.txt"
    with original.open("wb") as stream:
        stream.write(b"hello")
        if large:
            stream.truncate(10 * 1024 * 1024 + 1)
    gateway.selected = original
    row = dispatch(owner, request("session.create", {"mutation_id": uid(), "project_id": None, "title": "Files"}))["session"]
    scope = {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}
    selected = dispatch(owner, request("attachment.select", {**scope, "request_id": uid(), "limit": 1}))
    addition = {**scope, "request_id": uid(), "selection_ref": selected["items"][0]["selection_ref"]}
    added = dispatch(owner, request("attachment.add", addition))
    assert dispatch(owner, request("attachment.add", addition)) == added
    record = added["attachment"]
    assert record["kind"] == ("reference" if large else "copy")
    assert set(record) == {"id", "name", "size", "kind"}
    with owner.invocation(request("session.list")):
        binding = owner.issue_binding(scope["project_id"], scope["conversation_id"])
    source = binding.resolve_attachment(record["id"])
    if large:
        assert source.read_bytes is None and source.path_reference == str(original)
    else:
        assert source.path_reference is None and source.read_bytes() == b"hello"
    preview = dispatch(owner, request("attachment.preview", {**scope, "attachment_id": record["id"], "max_bytes": 5}))
    assert preview["bytes_base64"] == "aGVsbG8=" and preview["truncated"] == large
    removed = dispatch(owner, request("attachment.remove", {**scope, "request_id": uid(), "attachment_id": record["id"]}))
    assert removed["removed"] and original.exists()
    with pytest.raises(Exception, match="attachment_unavailable"):
        binding.resolve_attachment(record["id"])
    if not large:
        with pytest.raises(Exception, match="attachment_unavailable"):
            source.read_bytes()
    assert not dispatch(owner, request("attachment.list", scope))["attachments"]
    with pytest.raises(Exception, match="attachment_unavailable"):
        dispatch(owner, request("attachment.preview", {**scope, "attachment_id": record["id"]}))
