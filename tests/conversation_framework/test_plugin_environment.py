import json
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.plugin_environment import DECLARATION, GET, UPDATE
from core.conversation_framework.wire import FRAMEWORK_OPERATIONS
from tests.conversation_framework.test_native_plugin_management import envelope
from tests.yichen_llm_workbench.test_conversation_engineering import native


def _install(native, tmp_path, declaration):
    host, _, invoke, _ = native
    root = tmp_path / "inert"
    (root / "runtime").mkdir(parents=True)
    (root / DECLARATION).write_text(json.dumps(declaration), encoding="utf-8")
    (root / "page.html").write_text("<p>Static</p><script>DO_NOT_EXPOSE()</script>", encoding="utf-8")
    (root / "yichen-plugin.json").write_text(json.dumps({
        "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": "fixture.environment", "version": "1",
        "display_name": "Fixture", "files": ["page.html", DECLARATION], "page": "page.html",
    }), encoding="utf-8")
    host._plugins._select_directory = lambda: root

    def install():
        preview = invoke("conversation.framework.plugin.import.preview", request_id=uuid4().hex)
        plugin = invoke("conversation.framework.plugin.import.commit", expected_revision=preview["revision"],
                        mutation_id=uuid4().hex, preview_id=preview["preview_id"])["plugin"]
        return {"plugin_id": plugin["plugin_id"], "expected_digest": plugin["package_digest"]}
    return install, install()


def test_native_review_is_pinned_no_effect_and_no_grant(native, tmp_path):
    host, _, invoke, _ = native
    proposal = {"kind": "computer_environment", "requirement": "Example runtime", "reason": "Missing runtime"}
    install, scope = _install(native, tmp_path, proposal)
    assert GET not in FRAMEWORK_OPERATIONS and UPDATE not in FRAMEWORK_OPERATIONS
    first = invoke(GET, **scope)
    assert first["proposal"] == proposal and first["mode"] == "sandbox_only" and first["review"] == "pending"
    change = {**scope, "expected_token": first["token"], "action": "sandbox_with_host_review"}
    with pytest.raises(FrameworkError, match="native_operation_denied"), host.invocation(envelope(UPDATE, change), _control_only=True):
        pytest.fail("control interface must not expose plugin settings")
    with host.invocation(envelope(GET, scope)), pytest.raises(FrameworkError, match="plugin_access_denied"):
        host.dispatch(UPDATE, change)
    with pytest.raises(FrameworkError, match="plugin_access_denied"):
        invoke(UPDATE, **{**change, "action": "noted"})
    approved_mode = invoke(UPDATE, **change)
    with pytest.raises(FrameworkError, match="plugin_revision_conflict"):
        invoke(UPDATE, **change)
    reviewed = invoke(UPDATE, **scope, expected_token=approved_mode["token"], action="noted")
    assert reviewed == invoke(GET, **scope)
    assert reviewed["review"] == "noted" and reviewed["execution"] == "no_qualified_plugin_runner"
    revision = invoke("conversation.framework.plugin.list")["revision"]
    invoke("conversation.framework.plugin.remove", plugin_id=scope["plugin_id"], expected_revision=revision,
           mutation_id=uuid4().hex, confirm_internal_only=True)
    assert install() == scope
    fresh = invoke(GET, **scope)
    assert fresh["token"] != first["token"] and fresh["review"] == "pending" and fresh["mode"] == "sandbox_only"
    with pytest.raises(FrameworkError, match="plugin_revision_conflict"):
        invoke(UPDATE, **change)


def test_isolated_install_is_data_and_legacy_page_remains_static(native, tmp_path):
    _, _, invoke, _ = native
    _, scope = _install(native, tmp_path, {"kind": "isolated_install", "requirement": "Example v1", "reason": "Missing"})
    revision = invoke("conversation.framework.plugin.list")["revision"]
    invoke("conversation.framework.plugin.enable", plugin_id=scope["plugin_id"], enabled=True,
           expected_revision=revision, mutation_id=uuid4().hex)
    state = invoke(GET, **scope)
    reviewed = invoke(UPDATE, **scope, action="declined", expected_token=state["token"])
    assert reviewed["mode"] == "sandbox_only" and reviewed["review"] == "declined"
    page = invoke("conversation.framework.plugin.page", **scope)["content"]
    assert "Static" in page and "DO_NOT_EXPOSE" not in page


def test_invalid_proposal_cannot_supply_commands(native, tmp_path):
    _, _, invoke, _ = native
    _, scope = _install(native, tmp_path, {"kind": "isolated_install", "reason": "test", "requirement": "x", "command": "denied"})
    state = invoke(GET, **scope)
    assert state["proposal_invalid"] and state["proposal"] is None
    with pytest.raises(FrameworkError, match="plugin_access_denied"):
        invoke(UPDATE, **scope, action="noted", expected_token=state["token"])
