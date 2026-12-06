import json
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.conversation_framework import FRAMEWORK_OPERATIONS, FrameworkActor, FrameworkError
from core.conversation_framework.compaction_preference import (
    CompactionPreference, GET_COMPACTION_PREFERENCE, SET_COMPACTION_PREFERENCE,
)
from core.conversation_framework.native_host import NativeConversationHost


def test_compaction_preference_is_native_owner_only_revision_bound_and_persistent(tmp_path, monkeypatch):
    def open_host():
        return NativeConversationHost(roots=SimpleNamespace(data_root=tmp_path / "private"),
                                      model_options=lambda: (), tool_options=lambda: (), gateway=None,
                                      enable_plugin_mcp=False)

    def invoke(host, operation, payload, *, epoch="initial-epoch"):
        with host.invocation({"operation": operation, "payload": payload,
                              "owner_person_id": "owner", "subject_id": "principal",
                              "workspace_id": "workspace", "identity_epoch": epoch}) as incoming:
            return host.dispatch(incoming.operation, incoming.payload)

    assert {GET_COMPACTION_PREFERENCE, SET_COMPACTION_PREFERENCE}.isdisjoint(FRAMEWORK_OPERATIONS)
    host = open_host()
    try:
        with pytest.raises(FrameworkError, match="actor_denied"):
            host.dispatch(GET_COMPACTION_PREFERENCE, {})
        assert invoke(host, GET_COMPACTION_PREFERENCE, {}) == {"retain_percent": 15, "max_output_tokens": 32_000, "revision": 0}
        with monkeypatch.context() as patch:
            patch.setattr(host, "_resolve_actor", lambda: FrameworkActor("guest", "workspace", core_admin=False))
            with pytest.raises(FrameworkError, match="compaction_preference_denied"):
                invoke(host, SET_COMPACTION_PREFERENCE, {"retain_percent": 80, "expected_revision": 0})
            with pytest.raises(FrameworkError, match="compaction_preference_denied"):
                invoke(host, GET_COMPACTION_PREFERENCE, {})
        expected = {"retain_percent": 20, "max_output_tokens": 12_000, "revision": 1}
        assert invoke(host, SET_COMPACTION_PREFERENCE,
                      {"retain_percent": 20, "max_output_tokens": 12_000, "expected_revision": 0}) == expected
        assert invoke(host, SET_COMPACTION_PREFERENCE, {"retain_percent": 20, "expected_revision": 1}) == expected
        with pytest.raises(FrameworkError, match="compaction_preference_conflict"):
            invoke(host, SET_COMPACTION_PREFERENCE, {"retain_percent": 30, "expected_revision": 0})
        for invalid in (0, 101, True, "20", 20.5):
            with pytest.raises(FrameworkError, match="compaction_preference_invalid"):
                invoke(host, SET_COMPACTION_PREFERENCE, {"retain_percent": invalid, "expected_revision": 1})
        for invalid in (0, True, 32_001, "12000", 1.5):
            with pytest.raises(FrameworkError, match="compaction_preference_invalid"):
                invoke(host, SET_COMPACTION_PREFERENCE, {"retain_percent": 20, "max_output_tokens": invalid, "expected_revision": 1})
        with pytest.raises(FrameworkError, match="native_identity_changed"):
            invoke(host, GET_COMPACTION_PREFERENCE, {}, epoch="other-epoch")
        session = invoke(host, "conversation.framework.session.create",
                         {"mutation_id": uuid4().hex, "project_id": None, "title": "Policy test"})["session"]
        with host.invocation({"operation": GET_COMPACTION_PREFERENCE, "payload": {},
                              "owner_person_id": "owner", "subject_id": "principal",
                              "workspace_id": "workspace", "identity_epoch": "initial-epoch"}):
            binding = host.issue_binding(session["project_id"], session["session"]["conversation_id"])
            assert binding.read_compaction_retain_percent() == 20
            assert binding.read_interactive_limits() == (20, 12_000)
    finally:
        host.close()
    host = open_host()
    try:
        assert invoke(host, GET_COMPACTION_PREFERENCE, {}, epoch="new-epoch") == expected
    finally:
        host.close()


def test_damaged_optional_preference_does_not_block_conversation_admission(tmp_path):
    (tmp_path / "interactive-compaction.v1.json").write_bytes(b'{"retain_percent":"invalid"}')
    preference = CompactionPreference(tmp_path)
    assert preference.retain_percent() == 15
    assert preference.runtime_limits() == (15, 32_000)
    with pytest.raises(FrameworkError, match="compaction_preference_unavailable"):
        preference.dispatch(GET_COMPACTION_PREFERENCE, {})


def test_legacy_file_and_legacy_write_preserve_output_preference(tmp_path):
    (tmp_path / "interactive-compaction.v1.json").write_bytes(b'{"retain_percent":25,"revision":3}')
    preference = CompactionPreference(tmp_path)
    assert preference.runtime_limits() == (25, 32_000)
    assert preference.dispatch(SET_COMPACTION_PREFERENCE,
        {"retain_percent": 25, "max_output_tokens": 18_000, "expected_revision": 3}) == {
            "retain_percent": 25, "max_output_tokens": 18_000, "revision": 4}
    assert preference.dispatch(SET_COMPACTION_PREFERENCE, {"retain_percent": 30, "expected_revision": 4}) == {
        "retain_percent": 30, "max_output_tokens": 18_000, "revision": 5}


def test_default_output_does_not_expand_the_legacy_persisted_document(tmp_path):
    preference = CompactionPreference(tmp_path)
    path = tmp_path / "interactive-compaction.v1.json"
    assert preference.dispatch(SET_COMPACTION_PREFERENCE, {"retain_percent": 20, "expected_revision": 0}) == {
        "retain_percent": 20, "max_output_tokens": 32_000, "revision": 1}
    assert json.loads(path.read_bytes()) == {"retain_percent": 20, "revision": 1}
    preference.dispatch(SET_COMPACTION_PREFERENCE,
        {"retain_percent": 20, "max_output_tokens": 12_000, "expected_revision": 1})
    preference.dispatch(SET_COMPACTION_PREFERENCE,
        {"retain_percent": 20, "max_output_tokens": 32_000, "expected_revision": 2})
    assert json.loads(path.read_bytes()) == {"retain_percent": 20, "revision": 3}
