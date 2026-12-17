from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.shared.official_cli_wire import OFFICIAL_CLI_PLUGIN_ID
from core.conversation_framework.wire import FRAMEWORK_OPERATIONS, PLUGIN_GENERIC_CREATE
from tests.yichen_llm_workbench.test_conversation_engineering import native


def envelope(operation, payload):
    return {"owner_person_id": "local-person", "subject_id": "native-engineering-test",
            "workspace_id": "workspace", "identity_epoch": "fixture",
            "operation": operation, "payload": payload}


def test_external_cli_is_a_default_native_ordinary_launcher_not_a_project_or_import(native):
    host, _, invoke, _ = native
    catalog = invoke("conversation.framework.plugin.list")
    [plugin] = [row for row in catalog["plugins"] if row["plugin_id"] == OFFICIAL_CLI_PLUGIN_ID]
    assert plugin["install_source"] == "built_in" and plugin["enabled"]
    assert not plugin["has_page"] and not plugin["has_interactive_page"]
    assert OFFICIAL_CLI_PLUGIN_ID not in host._plugins._catalog.state.entries
    with pytest.raises(FrameworkError, match="plugin_not_found"):
        invoke("conversation.framework.plugin.remove", plugin_id=plugin["plugin_id"],
               expected_revision=catalog["revision"], mutation_id=uuid4().hex, confirm_internal_only=True)
    assert invoke("conversation.framework.plugin.list") == catalog


def test_generic_creation_claims_only_its_data_directory_and_opens_blank_page(native):
    host, _, invoke, _ = native
    assert PLUGIN_GENERIC_CREATE not in FRAMEWORK_OPERATIONS
    request = {"mutation_id": uuid4().hex, "expected_revision": 0, "display_name": "  Workspace One  "}
    assert invoke("conversation.framework.plugin.list")["can_create_generic"] is True
    with host.invocation(envelope("conversation.framework.plugin.list", {})):
        with pytest.raises(FrameworkError, match="plugin_access_denied"):
            host.dispatch(PLUGIN_GENERIC_CREATE, request)
    with host.invocation(envelope(PLUGIN_GENERIC_CREATE, request)):
        with pytest.raises(FrameworkError, match="plugin_access_denied"):
            host.dispatch(PLUGIN_GENERIC_CREATE, {**request, "display_name": "Not the request"})
    result = invoke(PLUGIN_GENERIC_CREATE, **request)
    plugin = result["plugin"]
    assert result["status"] == "created" and result["revision"] == 1
    assert plugin["enabled"] and plugin["display_name"] == "Workspace One"
    assert invoke(PLUGIN_GENERIC_CREATE, **request) == result
    lookup = "conversation.framework.plugin.mutation.receipt"
    lookup_payload = {"operation": "create.generic", "request": request}
    with host.invocation(envelope(lookup, lookup_payload)):
        assert host.dispatch(lookup, lookup_payload) == {"status": "committed"}
    owner = host._plugins
    [workspace] = list((owner._catalog.root / "workspaces").iterdir())
    assert workspace.is_dir() and not list(workspace.iterdir())
    assert not any(part in workspace.name for part in ("Workspace", "One"))
    opened = invoke("conversation.framework.plugin.interactive.open", plugin_id=plugin["plugin_id"],
                    expected_digest=plugin["package_digest"])
    assert opened["page"]["title"] == "Workspace One"
    assert opened["page"]["collections"] == [] and opened["records"] == []
    invoke("conversation.framework.plugin.remove", plugin_id=plugin["plugin_id"],
           expected_revision=1, mutation_id=uuid4().hex, confirm_internal_only=True)
    assert workspace.is_dir()


def test_project_plugin_scope_does_not_carry_into_regular_native_or_control(native, tmp_path):
    host, _, invoke, session = native
    directory = tmp_path / "project-plugin"
    directory.mkdir()
    scope, _ = session(directory)
    project_id = scope["project_id"]
    operation = "conversation.framework.project.plugin.view"
    request = {"project_id": project_id}
    assert operation not in FRAMEWORK_OPERATIONS
    [project] = invoke("conversation.framework.project.list")["projects"]
    assert project["capabilities"]["inspect_project_plugin"] is True
    assert "manage_project_plugin" not in project["capabilities"]
    assert invoke(operation, **request)["binding"] is None
    with pytest.raises(FrameworkError, match="native_operation_denied"):
        with host.invocation(envelope(operation, request), _control_only=True):
            pytest.fail("Project plugin must not enter Beichen conversation control")
    with host.invocation(envelope("conversation.framework.project.list", {})):
        with pytest.raises(FrameworkError, match="project_plugin_management_denied"):
            host.dispatch(operation, request)
    with host.invocation(envelope(operation, request)):
        with pytest.raises(FrameworkError, match="project_plugin_management_denied"):
            host.dispatch(operation, {"project_id": uuid4().hex})
    assert invoke(operation, **request)["binding"] is None
