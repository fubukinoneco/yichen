from contextlib import closing
from hashlib import sha256
from pathlib import Path
from queue import Queue
from threading import Lock, Thread
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.native_host import NATIVE_INVOKE, NativeConversationHost
from core.conversation_framework.project_archive import BASE, ProjectArchive
from core.conversation_framework.project_archive_codec import encode, navigation
from core.conversation_framework.storage import canonical
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGateway, SidecarHostGatewayError, SidecarRequest
from core.yichen_llm_workbench.v2.agent_runtime.contracts import READ_EVENTS
from core.yichen_llm_workbench.v2.sidecar_runtime import WorkbenchV2SidecarRuntime


def test_expired_project_confirmation_cannot_approve_the_next_picker(tmp_path):
    outbound = Queue()
    gateway = SidecarHostGateway()
    gateway.bind(SimpleNamespace(write=outbound.put))
    owner = SimpleNamespace(
        _request_actor=lambda: object(),
        _native_lock=Lock(),
        _native_identity=("owner", "subject", "workspace", "epoch"),
        _native_gateway=gateway,
    )

    def request(action, payload, *, timeout):
        timeout = 0.02 if action == "project.archive.confirm" else 2.0
        return NativeConversationHost._native_request(owner, action, payload, timeout=timeout)

    archive = ProjectArchive(SimpleNamespace(_native_request=request), tmp_path)
    with pytest.raises(FrameworkError) as timeout:
        archive.native("confirm", message="Confirm the first import")
    assert timeout.value.code == "conversation.framework.project_plugin_archive_dialog_timed_out"
    old = outbound.get_nowait()
    assert old["parent_request_id"] == "conversation-project-archive-dialog"
    assert old["payload"] == {
        "owner_person_id": "owner", "subject_id": "subject", "workspace_id": "workspace",
        "identity_epoch": "epoch", "action": "project.archive.confirm", "payload": {"message": "Confirm the first import"},
    }

    def deliver(request, payload):
        gateway.resolve({"type": "host_result", "protocol_version": request["protocol_version"],
                         "gateway_request_id": request["gateway_request_id"], "payload": payload})

    results = Queue()

    def picker():
        try:
            results.put(archive.native("open"))
        except SidecarHostGatewayError as exc:
            results.put(exc)

    thread = Thread(target=picker)
    thread.start()
    try:
        new = outbound.get(timeout=1)
        assert new["parent_request_id"] == old["parent_request_id"]
        assert new["gateway_request_id"] != old["gateway_request_id"]
        assert new["payload"]["action"] == "project.archive.open"
        deliver(old, {"approved": True})
        deliver(new, {"path": None})
        assert results.get(timeout=1) == {"path": None}
    finally:
        thread.join(timeout=3)
    assert not thread.is_alive()


@pytest.mark.parametrize("action", ["project.archive.current", "project.archive.skill", "project.archive.open.extra"])
def test_archive_route_keeps_non_dialog_operations_on_existing_transport(action):
    owner = SimpleNamespace(
        _request_actor=lambda: object(),
        _native_lock=Lock(),
        _native_identity=("owner", "subject", "workspace", "epoch"),
        _native_gateway=SimpleNamespace(request=lambda **frame: frame),
    )
    assert NativeConversationHost._native_request(owner, action, {})["parent_request_id"] == "conversation-framework-native"


def test_native_busy_returns_archive_error(tmp_path):
    def busy(*args, **kwargs):
        raise SidecarHostGatewayError("conversation.framework.project_plugin_archive_dialog_busy")

    archive = ProjectArchive(SimpleNamespace(_native_request=busy), tmp_path)
    with pytest.raises(FrameworkError) as failure:
        archive.native("open")
    assert failure.value.code == "conversation.framework.project_plugin_archive_dialog_busy"


def test_non_dialog_timeout_is_not_reported_as_no_write(tmp_path):
    timeout = SidecarHostGatewayError("sidecar.host_request_timed_out")

    def current(*args, **kwargs):
        raise timeout

    archive = ProjectArchive(SimpleNamespace(_native_request=current), tmp_path)
    with pytest.raises(SidecarHostGatewayError) as failure:
        archive.native("current")
    assert failure.value is timeout


def test_timeout_on_final_import_confirmation_does_not_commit_or_reuse_preview(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    parent = tmp_path / "destination"
    parent.mkdir()
    source = tmp_path / "project.zip"
    source.write_bytes(encode(navigation("QA", "", 1, True), {"folders/root-1/marker.txt": b"fixture"}))

    def native(action, payload, *, timeout):
        if action == "project.archive.confirm":
            raise SidecarHostGatewayError("sidecar.host_request_timed_out")
        return {"project.archive.open": {"path": str(source)}, "project.archive.parent": {"path": str(parent)},
                "project.archive.current": {"current": True}}[action]

    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=None, enable_plugin_mcp=False)) as host:
        monkeypatch.setattr(host, "_native_request", native)

        def invoke(operation, **payload):
            frame = {"owner_person_id": "local", "subject_id": "person", "workspace_id": "space", "identity_epoch": "epoch",
                     "operation": BASE + operation, "payload": payload}
            with host.invocation(frame):
                return host.dispatch(frame["operation"], payload)

        preview = invoke("preview_import")
        with pytest.raises(FrameworkError) as failure:
            invoke("import", preview_ref=preview["preview_ref"], destination="choose")
        assert failure.value.code == "conversation.framework.project_plugin_archive_dialog_timed_out"
        assert not host._catalog.state.mutations and not host._catalog.state.projects and not list(parent.iterdir())
        with pytest.raises(FrameworkError) as consumed:
            invoke("import", preview_ref=preview["preview_ref"], destination="choose")
        assert consumed.value.code == "conversation.framework.project_plugin_archive_invalid"
        assert invoke("preview_import")["preview_ref"] != preview["preview_ref"]


def test_same_owner_survives_late_confirmation_and_distinguishes_lost_receipt(tmp_path, monkeypatch):
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    baseline, pending = tmp_path / "baseline.zip", tmp_path / "pending.zip"
    original, existing = tmp_path / "original", tmp_path / "existing"
    original.mkdir()
    existing.mkdir()
    marker = existing / "marker.txt"
    marker.write_bytes(b"not owned by the plugin")
    chats = {"format": "yichen.project-chat-text.v1", "children": [], "sessions": [{
        "project": 0, "title": "Previous chat", "messages": [
            {"role": "user", "channel": None, "text": "Keep this transcript", "turn": 0, "confirmed": False},
        ],
    }]}
    baseline.write_bytes(encode(navigation("Original", "", 1, False), {"chats.json": canonical(chats)}))
    pending.write_bytes(encode(navigation("Next", "", 1, False), {}))
    selected = baseline
    decision = "approve"
    expired = None
    gateway = SidecarHostGateway()

    def reply(request, payload):
        gateway.resolve({"type": "host_result", "protocol_version": request["protocol_version"],
                         "gateway_request_id": request["gateway_request_id"], "payload": payload})

    def desktop(frame):
        nonlocal expired
        action = frame["payload"]["action"]
        choices = {"project.archive.open": {"path": str(selected)},
                   "project.archive.bind": {"path": str(original if selected == baseline else existing)},
                   "project.archive.current": {"current": True}}
        if action != "project.archive.confirm":
            reply(frame, choices[action])
        elif decision == "hold":
            expired = frame
        elif decision == "reject_with_late_yes":
            assert expired is not None and expired["gateway_request_id"] != frame["gateway_request_id"]
            reply(expired, {"approved": True})
            reply(frame, {"approved": False})
        else:
            reply(frame, {"approved": True})

    gateway.bind(SimpleNamespace(write=desktop))
    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=gateway, enable_plugin_mcp=False)) as host:
        native = host._native_request
        monkeypatch.setattr(host, "_native_request", lambda action, payload, *, timeout:
                            native(action, payload, timeout=0.02 if decision == "hold" else timeout))
        runtime = WorkbenchV2SidecarRuntime.__new__(WorkbenchV2SidecarRuntime)
        runtime._interactive_framework = host

        def invoke(operation, *, lose_receipt=False, **payload):
            frame = {"owner_person_id": "local", "subject_id": "person", "workspace_id": "space",
                     "identity_epoch": "epoch", "operation": operation, "payload": payload}
            results, failures = [], []
            responder = SimpleNamespace(complete=lambda data: None if lose_receipt else results.append(data),
                                        fail=failures.append)
            runtime.handle(SidecarRequest(uuid4().hex, NATIVE_INVOKE, {}, frame, 1024 * 1024), responder, None)
            if failures:
                assert not results and len(failures) == 1
                return {"failure": failures[0]}
            return results[0] if results else None

        def preview():
            return invoke(BASE + "preview_import")["preview_ref"]

        installed = invoke(BASE + "import", preview_ref=preview(), destination="bind")
        session, = host._catalog.state.sessions.values()
        scope = {"project_id": installed["project_id"], "conversation_id": session.conversation_id}
        before = invoke(READ_EVENTS, **scope)
        assert [event["payload"]["text"] for event in before["events"]] == ["Keep this transcript"]
        baseline_projects = set(host._catalog.state.projects)
        baseline_mutations = set(host._catalog.state.mutations)

        selected, decision = pending, "hold"
        token = preview()
        assert invoke(BASE + "import", preview_ref=token, destination="bind") == {
            "failure": "conversation.framework.project_plugin_archive_dialog_timed_out",
        }
        assert expired is not None and set(host._catalog.state.mutations) == baseline_mutations
        assert set(host._catalog.state.projects) == baseline_projects and invoke(READ_EVENTS, **scope) == before

        decision = "reject_with_late_yes"
        retry = preview()
        assert retry != token
        assert invoke(BASE + "import", preview_ref=retry, destination="bind") == {"status": "cancelled"}
        assert set(host._catalog.state.mutations) == baseline_mutations
        assert set(host._catalog.state.projects) == baseline_projects and invoke(READ_EVENTS, **scope) == before

        decision = "approve"
        committed = preview()
        assert invoke(BASE + "import", preview_ref=committed, destination="bind", lose_receipt=True) is None
        [new_id] = set(host._catalog.state.projects) - baseline_projects
        assert host._catalog.state.projects[new_id].title == "Next"
        assert len(set(host._catalog.state.mutations) - baseline_mutations) == 1
        assert invoke(READ_EVENTS, **scope) == before and marker.read_bytes() == b"not owned by the plugin"


def test_original_02_release_preserves_bound_file_and_project(tmp_path, monkeypatch):
    from tests.conversation_framework.test_project_plugin_native_phases import frame

    samples = Path(__file__).resolve().parents[2] / "work" / "project-plugin-acceptance" / "samples"
    source = tmp_path / "original-02.zip"
    raw = (samples / "02-project-bind-existing.zip").read_bytes()
    assert sha256(raw).hexdigest() == "e7c047ad7127a0806c4aa90b9bf737cb59bc9420d4e9313eb1f2288cf1ae5c4a"
    source.write_bytes(raw)
    roots = SimpleNamespace(data_root=tmp_path / "data", resource_root=tmp_path / "resources")
    roots.data_root.mkdir()
    roots.resource_root.mkdir()
    bound = tmp_path / "existing-folder"
    bound.mkdir()
    marker = bound / "marker.txt"
    before = (samples / "existing-folder" / "marker.txt").read_bytes()
    marker.write_bytes(before)
    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=None, enable_plugin_mcp=False)) as host:
        monkeypatch.setattr(host._project_archive, "native", lambda action, **payload: {
            "open": {"path": str(source)}, "bind": {"path": str(bound)},
            "confirm": {"approved": True}, "current": {"current": True},
        }[action])
        preview = frame(host, "plugin.archive.preview_import", {})
        imported = frame(host, "plugin.archive.import", {"preview_ref": preview["preview_ref"], "destination": "bind"})
        project = host._catalog.state.projects[imported["project_id"]]
        assert [Path(grant.display_path) for grant in project.directory_grants()] == [bound]
        assert not host._catalog.state.sessions and marker.read_bytes() == before
        request = {"mutation_id": uuid4().hex, "project_id": project.project_id,
                   "plugin_id": imported["plugin_id"], "expected_revision": project.revision}
        claim = frame(host, "plugin.release", request, project_plugin_phase={"kind": "begin"})
        assert claim["effect"] == "none"
        released = frame(host, "plugin.release", request, project_plugin_phase={
            "kind": "complete", "operation_id": claim["operation_id"], "registration": None,
            "withdrawal": None, "access_revision": None,
        })
        assert released["status"] == "committed"
        remaining = host._catalog.state.projects[project.project_id]
        assert remaining.project_plugin is None and remaining.directory_grants() == project.directory_grants()
        assert not host._catalog.state.sessions and marker.read_bytes() == before
