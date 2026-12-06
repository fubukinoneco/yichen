from uuid import uuid4

from core.conversation_framework.storage import digest
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState

from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _physical, native, start


def test_project_skill_read_only_does_not_restrict_existing_maintenance_write(native, tmp_path, monkeypatch):
    host, _, invoke, session = native
    root = tmp_path / "maintenance"
    root.mkdir()
    scope, binding = session(root)
    turn = start(binding)
    [project] = invoke("conversation.framework.project.list")["projects"]
    [directory] = project["directories"]
    request = {
        "mutation_id": uuid4().hex,
        "project_id": scope["project_id"],
        "expected_revision": project["revision"],
        "expected_plugin_id": None,
        "directory_access": {directory["grant_ref"]: "read"},
    }
    action = "project.plugin.prepare"
    with host.invocation({
        "owner_person_id": "local-person",
        "subject_id": "native-engineering-test",
        "workspace_id": "workspace",
        "identity_epoch": "fixture",
        "operation": "conversation.framework.project.list",
        "payload": {},
    }):
        actor = host._actor()
        monkeypatch.setattr(host, "_authorize_project_plugin_management",
                            lambda current, operation, fingerprint: current is actor and operation == action
                            and fingerprint == digest([action, request]))
        host.prepare_project_plugin(request)

    # Use the original live maintenance turn, not a new binding or a widened fixture.
    result = _physical(host, binding, turn, REFS["write_text"], {
        "path": "maintained.txt", "expected_sha256": None, "content": "written in maintenance",
    })
    assert result.state is ToolAttemptState.SUCCEEDED
    assert (root / "maintained.txt").read_text(encoding="utf-8") == "written in maintenance"
