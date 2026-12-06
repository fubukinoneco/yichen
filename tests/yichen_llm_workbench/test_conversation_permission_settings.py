from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework.additional_directories import LIST_ADDITIONAL_DIRECTORIES, REVOKE_ADDITIONAL_DIRECTORY
from core.conversation_framework.contracts import DirectoryGrant, FrameworkActor, FrameworkError, ToolCapability
from core.conversation_framework.native_host import NativeConversationHost
from core.conversation_framework.owner import ConversationFramework
from core.conversation_framework.permission_policy import RegisteredSubject
from core.conversation_framework.permission_settings import GET_PERMISSION_DEFAULTS, GET_PERMISSIONS, SET_PERMISSIONS, PermissionSettings

WORKSPACE = "local"
OWNER = FrameworkActor("owner", WORKSPACE, core_admin=True)
MEMBER = "server:workspace:registered"
TOOL = "tool:configured"
MODEL = "model:granted"
MODELS = (MODEL, "model:not-granted")
PREFIX = "conversation.framework."


def registration(kind="member", status="active", core=False, revision=0):
    return {"subject_id": MEMBER, "display_name": "Same display name", "kind": kind, "status": status,
            "core_admin": core, "registration_revision": revision}


def roster(*registrations):
    return {"server_status": "ready", "subjects": [
        {"subject_id": OWNER.subject_id, "display_name": "Same display name", "kind": "local_owner",
         "status": "active", "core_admin": True}, *registrations,
    ]}


def call(framework, op, **values):
    if op.endswith((".create", ".delete", ".update")):
        values.setdefault("mutation_id", uuid4().hex)
    return framework.dispatch(PREFIX + op, values)


def session_ref(row):
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


def setup(tmp_path, current_registration, actor_id):
    framework = None

    def bound(subject, workspace):
        if workspace != WORKSPACE:
            return None
        if subject == OWNER.subject_id:
            return OWNER
        if subject == MEMBER and current_registration[0] is not None:
            return framework.registered_permission_actor(RegisteredSubject.model_validate(current_registration[0]), workspace)
        return None

    framework = ConversationFramework(
        tmp_path, resolve_actor=lambda: bound(actor_id[0], WORKSPACE), resolve_bound_actor=bound,
        model_options=lambda: MODELS, tool_options=lambda: (TOOL,),
        create_internal_directory=lambda _, key: DirectoryGrant(key, "local-workspace"),
        policy_capability=lambda _, __, ___, arguments: (
            ToolCapability("denied") if arguments.get("blocked") else
            ToolCapability("approvable", preview={"operation": "test"}, requires_human_approval=arguments.get("human", False))
        ),
    )
    port = PermissionSettings(framework, roster=lambda: roster(*filter(None, current_registration)),
        model_options=lambda: [{"ref": ref, "channel_id": "local-channel", "display_name": ref} for ref in MODELS])
    return framework, port


def test_exact_registered_principal_ceiling_and_grant_are_live_and_durable(tmp_path):
    current_registration, actor_id = [registration()], [OWNER.subject_id]
    framework, port = setup(tmp_path, current_registration, actor_id)
    try:
        source = port.dispatch(GET_PERMISSIONS, {})
        assert [row["subject_id"] for row in source["subjects"]] == [OWNER.subject_id, MEMBER]
        assert source["subject"] is None and source["revision"] == 0
        request = {"kind": "subject", "subject_id": MEMBER, "expected_revision": 0,
                   "ceiling": {"features": ["project.read", "session.read", "session.create", "session.send", "attachment.read", "tool.execute"],
                               "model_refs": [MODEL], "tool_refs": [TOOL]}}
        for changed, code in (
            ({**request, "subject_id": "forged"}, "permission_subject_unavailable"),
            ({**request, "subject_id": OWNER.subject_id}, "permission_subject_denied"),
            ({**request, "core_admin": True}, "permission_request_invalid"),
            ({**request, "ceiling": {**request["ceiling"], "model_refs": ["not-published"]}}, "permission_option_unavailable"),
        ):
            with pytest.raises(FrameworkError, match=code):
                port.dispatch(SET_PERMISSIONS, changed)
        result = port.dispatch(SET_PERMISSIONS, request)
        assert result["revision"] == 1
        with pytest.raises(FrameworkError, match="permission_revision_conflict"):
            port.dispatch(SET_PERMISSIONS, request)
        assert port.dispatch(SET_PERMISSIONS, {**request, "expected_revision": 1}) == result
        project = call(framework, "project.create", title="Owner project")["project"]
        root = call(framework, "session.create", title="Owner session", project_id=project["project_id"],
                    permission_mode="full")["session"]
        other = call(framework, "session.create", title="Other session", project_id=project["project_id"])["session"]
        ref = session_ref(root)
        port.dispatch(SET_PERMISSIONS, {"kind": "grant", "expected_revision": project["revision"], "target": {
            "project_id": project["project_id"], "conversation_id": None}, "subject_id": MEMBER, "rights": ["read"]})
        port.dispatch(SET_PERMISSIONS, {"kind": "grant", "expected_revision": root["revision"], "target": ref,
            "subject_id": MEMBER, "rights": ["read", "send"]})
        actor_id[0] = MEMBER
        with pytest.raises(FrameworkError, match="permission_settings_denied"):
            port.dispatch(GET_PERMISSIONS, {})
        assert port.dispatch(GET_PERMISSION_DEFAULTS, {}) == {"allowed_modes": ["user_approval"], "default_mode": "user_approval"}
        assert call(framework, "project.list")["projects"][0]["directory_display_path"] is None
        assert framework.attachment_scope(ref["conversation_id"])[1].directory_grant_refs == ()
        assert framework.attachment_scope(ref["conversation_id"])[1].directory_grant_ref is None
        with pytest.raises(FrameworkError, match="session_denied"):
            framework.issue_binding(**session_ref(other))
        with pytest.raises(FrameworkError, match="permission_mode_denied"):
            call(framework, "session.create", title="Mode denied", project_id=None, permission_mode="full")
        binding = framework.issue_binding(**ref)
        assert binding.model_refs == (MODEL,) and binding.tool_refs == (TOOL,)
        assert framework._issued[binding].scope.permission_mode == "user_approval"
        assert binding.authorize("model", MODEL, None) is True
        assert binding.authorize("model", "model:not-granted", None) is False
        actor_id[0] = OWNER.subject_id
        port.dispatch(SET_PERMISSIONS, {**request, "expected_revision": 1, "ceiling": {**request["ceiling"], "model_refs": []}})
        assert not framework.validate_binding(binding)
        assert binding.authorize("model", MODEL, None) is False
    finally:
        framework.close()

    framework, port = setup(tmp_path, current_registration, actor_id)
    try:
        recovered = port.dispatch(GET_PERMISSIONS, {"subject_id": MEMBER, "target": ref})
        assert recovered["subject"]["revision"] == 2
        assert recovered["subject"]["ceiling"]["model_refs"] == []
        assert recovered["grant"]["rights"] == ["read", "send"]
        actor_id[0] = MEMBER
        binding = framework.issue_binding(**ref)
        current_registration[0] = registration(status="inactive", revision=2)
        assert not framework.validate_binding(binding)
        with pytest.raises(FrameworkError, match="actor_denied"):
            framework.issue_binding(**ref)
    finally:
        framework.close()


def test_defaults_and_custom_rules_do_not_override_owner_ceiling_or_human_gate(tmp_path):
    framework, port = setup(tmp_path, [registration()], [OWNER.subject_id])
    try:
        old = call(framework, "session.create", title="Old default", project_id=None)["session"]
        update = port.dispatch(SET_PERMISSIONS, {"kind": "defaults", "expected_revision": 0,
            "default_mode": "custom", "custom_rules": {TOOL: "allow"}})
        assert update["revision"] == 1
        row = call(framework, "session.create", title="New default", project_id=None)["session"]
        assert row["permission_mode"] == "custom"
        assert old["permission_mode"] == "user_approval"
        binding = framework.issue_binding(**session_ref(row))
        context = framework._issued[binding]
        for arguments, expected in (({}, "allow"), ({"blocked": True}, "deny"), ({"human": True}, "user_approval")):
            policy, _ = framework._tool_policy(context, TOOL, arguments)
            assert framework._tool_approval_mode(context.scope.permission_mode, policy) == expected
        port.dispatch(SET_PERMISSIONS, {"kind": "defaults", "expected_revision": 1, "default_mode": "custom",
            "custom_rules": {TOOL: "deny"}})
        assert not framework.validate_binding(binding)
    finally:
        framework.close()


def test_beichen_core_is_current_registration_not_a_name_or_policy_override(tmp_path):
    current, actor_id = [registration("host_framework", core=True, revision=3)], [OWNER.subject_id]
    framework, port = setup(tmp_path, current, actor_id)
    try:
        assert port.dispatch(GET_PERMISSIONS, {})["subjects"][1]["core_admin"] is True
        with pytest.raises(FrameworkError, match="permission_subject_denied"):
            port.dispatch(SET_PERMISSIONS, {"kind": "subject", "subject_id": MEMBER, "expected_revision": 0,
                "ceiling": {"features": ["session.send"]}})
        row = call(framework, "session.create", title="Core only", project_id=None)["session"]
        actor_id[0] = MEMBER
        binding = framework.issue_binding(**session_ref(row))
        current[0] = registration("host_framework", core=False, revision=4)
        assert not framework.validate_binding(binding)
        with pytest.raises(FrameworkError, match="session_denied"):
            framework.issue_binding(**session_ref(row))
        actor_id[0] = OWNER.subject_id
        current[0] = registration(core=True)
        with pytest.raises(FrameworkError, match="permission_roster_unavailable"):
            port.dispatch(GET_PERMISSIONS, {})
    finally:
        framework.close()


class Gateway:
    def __init__(self):
        self.path = None
        self.selects = 0
        self.on_select = lambda: None

    def request(self, **request):
        payload = request["payload"]
        assert payload["subject_id"] == OWNER.subject_id
        if payload["action"] == "permission.roster":
            assert payload["payload"] == {}
            return roster(registration())
        if payload["action"] == "directory.access.select":
            assert set(payload["payload"]) == {"directory", "access"}
            self.selects += 1
            self.on_select()
            return {"path": self.path}
        assert payload["action"] == "browser.close_owned"
        return {"closed": 0}


def native_call(framework, operation, payload):
    with framework.invocation({"owner_person_id": "person", "subject_id": OWNER.subject_id, "workspace_id": WORKSPACE,
                               "identity_epoch": "epoch", "operation": operation, "payload": payload}):
        return framework.dispatch(operation, payload)


def native_host(root, gateway):
    host = NativeConversationHost(roots=SimpleNamespace(data_root=root, resource_root=root.parent / "resources"), model_options=lambda: MODELS,
        tool_options=lambda: (TOOL,), gateway=gateway, enable_plugin_mcp=False)
    host._additional_directories._validate_directory = lambda value: host.directory_authority.inspect_directory(Path(value))
    return host


def test_additional_directory_exact_selection_live_rights_revoke_and_cleanup(tmp_path):
    gateway = Gateway()
    root = tmp_path / "data"
    extra = tmp_path / "extra"
    extra.mkdir()
    (extra / "keep.txt").write_text("untouched")
    other = tmp_path / "other"
    other.mkdir()
    host = native_host(root, gateway)
    try:
        assert native_call(host, GET_PERMISSIONS, {})["subjects"][1]["subject_id"] == MEMBER
        def create(title):
            return native_call(host, PREFIX + "session.create", {
                "mutation_id": uuid4().hex, "title": title, "project_id": None,
            })["session"]
        row, sibling = create("Scope"), create("Sibling")
        ref = session_ref(row)
        payload = {"owner_person_id": "person", "subject_id": OWNER.subject_id, "workspace_id": WORKSPACE,
                   "identity_epoch": "epoch", "operation": GET_PERMISSIONS, "payload": {}}
        with host.invocation(payload):
            binding, sibling_binding = host.issue_binding(**ref), host.issue_binding(**session_ref(sibling))
        turn = uuid4().hex
        binding.transition(turn, "queued")
        expected = host.directory_authority.inspect_directory(extra)
        values = {"path": str(extra), "access": "read", "effect_id": "effect", "expected_identity": expected}
        gateway.path = str(other)
        with pytest.raises(FrameworkError, match="directory_selection_changed"):
            host.request_additional_directory(binding, **values, is_current=lambda: True)
        gateway.path = str(extra)
        checks = iter((True, True, False))
        with pytest.raises(FrameworkError, match="directory_access_denied"):
            host.request_additional_directory(binding, **values, is_current=lambda: next(checks))
        assert not host.additional_directory_grants(binding, access="read")
        grant = host.request_additional_directory(binding, **values, is_current=lambda: True)
        assert gateway.selects == 3
        assert host.request_additional_directory(binding, **values, is_current=lambda: True) == grant
        assert gateway.selects == 3
        assert host.additional_directory_grants(binding, access="read") == (grant["grant_ref"],)
        assert host.additional_directory_grants(binding, access="write") == ()
        assert host.additional_directory_grants(sibling_binding, access="read") == ()
        with pytest.raises(FrameworkError, match="directory_selection_changed"):
            host.request_additional_directory(binding, **{**values, "expected_identity": (extra, -1, -1)}, is_current=lambda: True)
        state = native_call(host, LIST_ADDITIONAL_DIRECTORIES, ref)
        assert state["grants"] == [{key: grant[key] for key in ("grant_ref", "access", "display_path")}]
        with pytest.raises(FrameworkError, match="directory_access_conflict"):
            native_call(host, REVOKE_ADDITIONAL_DIRECTORY, {**ref, "grant_ref": grant["grant_ref"], "expected_revision": 0})
        state = native_call(host, REVOKE_ADDITIONAL_DIRECTORY, {
            **ref, "grant_ref": grant["grant_ref"], "expected_revision": state["revision"],
        })
        assert state["grants"] == [] and host.additional_directory_grants(binding, access="read") == ()
        with pytest.raises(FrameworkError, match="directory_access_denied"):
            host.request_additional_directory(binding, **values, is_current=lambda: True)
        binding.transition(turn, "completed")
        native_call(host, PREFIX + "session.delete", {**ref, "mutation_id": uuid4().hex,
            "expected_revision": state["revision"], "expected_owner_epoch": row["owner_epoch"]})
        with pytest.raises(FileNotFoundError):
            host.directory_authority.grant_identity(OWNER, grant["grant_ref"])
        assert (extra / "keep.txt").read_text() == "untouched"
    finally:
        host.close()
