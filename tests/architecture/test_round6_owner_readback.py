"""Finite owner readbacks, not sealed predecessor or upgrade acceptance."""
from __future__ import annotations

import ast
from functools import lru_cache
import hashlib
import importlib.util
import json
import os
from pathlib import Path
from uuid import uuid4

import pytest
from pydantic import ValidationError

from core.conversation_framework.attachments import ConversationAttachments, SelectedFile
from core.conversation_framework.compaction_preference import (
    CompactionPreference, GET_COMPACTION_PREFERENCE, SET_COMPACTION_PREFERENCE,
)
from core.conversation_framework.contracts import FrameworkError
from core.llm_core.search_channels import BeichenSearchChannels, SearchChannelError, _SearchSettings
from core.yichen_llm_workbench.v2.child_model_notes import ChildModelNotesAuthority, SetChildModelNotes
from core.yichen_llm_workbench.v2.config import ConfigError
from core.yichen_llm_workbench.v2.conversations.history import ConversationHistory
from core.yichen_llm_workbench.v2.provider_management import provider_model_option_ref

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("round6_owner_checker", ROOT / "tools/architecture/check_release_schema_matrix.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)


def catalog():
    return json.loads(CHECKER.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))


def leaf(value, owner_id, leaf_id):
    return next(leaf for owner in value["owners"] if owner["owner"] == owner_id
                for leaf in owner["leaves"] if leaf["leaf_id"] == leaf_id)


@lru_cache(maxsize=1)
def sealed_round6_sources():
    root = ROOT / "build/v019a02"
    manifest_path = root / "yichen-release-manifest.json"
    input_path = root / "release-source-inputs.json"
    if not manifest_path.is_file() or not input_path.is_file():
        pytest.skip("The exact archived Round 6 source receipt is not retained here.")
    raw = manifest_path.read_bytes()
    assert hashlib.sha256(raw).hexdigest() == "16e818fa312aa2e89f86278c531fadb345d5eaf7db07a4d6bddbe67dbc8709c7"
    manifest = json.loads(raw)
    raw_inputs = input_path.read_bytes()
    sealed_inputs = next(row for row in manifest["program_files"] if row["path"] == input_path.name)
    assert hashlib.sha256(raw_inputs).hexdigest() == sealed_inputs["sha256"]
    return (
        {row["source_id"]: row for row in manifest["maintenance"]["persistent_owner_catalog"]["source_bindings"]},
        {row["path"]: row["sha256"] for row in json.loads(raw_inputs)["files"] if "sha256" in row},
    )


def round6_source_for_inverse(source_id):
    bindings, file_hashes = sealed_round6_sources()
    binding = bindings[source_id]
    relative = binding["path"]
    explicit = os.environ.get("YICHEN_ROUND6_REVIEWED_SOURCE_ROOT")
    candidates = (Path(explicit) / relative,) if explicit else (ROOT / "build/lib" / relative, ROOT / relative)
    for path in candidates:
        if path.is_file() and hashlib.sha256(path.read_bytes()).hexdigest() == file_hashes[relative]:
            assert CHECKER.source_snapshot(path, binding["selector"]) == {"sha256": binding["sha256"]}
            return path, binding["selector"]
    if explicit:
        pytest.fail(f"The supplied Round 6 source does not match the archived input: {relative}")
    pytest.skip(f"The exact archived Round 6 source is not retained: {relative}")


def test_new_private_preferences_and_diagnostic_domain_have_owned_roots_and_real_codecs():
    value = catalog()
    CHECKER.validate_catalog_coverage(CHECKER.validate_persistent_catalog(value))
    compaction = leaf(value, "yichen.conversation_framework", "compaction-preference")
    notes = leaf(value, "yichen.llm_workbench", "child-model-notes")
    log = leaf(value, "yichen.diagnostics", "workbench-support-log")
    assert compaction["root_binding"]["paths"] == ["conversation_framework/interactive-compaction.v1.json"]
    assert compaction["format_descriptor"] == {"kind": "unversioned_codec"}
    assert notes["root_binding"]["paths"] == ["v2_control/child_model_notes.json"]
    assert notes["format_descriptor"] == {
        "kind": "literal", "read_versions": ["1.0"], "write_versions": ["1.0"], "source_bindings": ["s0561"],
    }
    assert log["root_binding"]["paths"] == ["logs/llm_workbench/support/workbench-support-{id}.jsonl"]
    assert all(item["probe_binding"]["runtime_status"] == "not_runtime_verified" for item in (compaction, notes, log))
    assert compaction["preservation"] == notes["preservation"] == "authoritative"


def test_dependency_state_staging_is_bounded_and_not_a_pending_activation_authority():
    value = catalog()
    CHECKER.validate_catalog_coverage(CHECKER.validate_persistent_catalog(value))
    staging = leaf(value, "yichen.maintenance", "dependency-state-staging")
    assert staging["parent"] == "dependency-state"
    assert staging["root_binding"]["paths"] == ["deps/cpu.staging.json", "deps/shared-gpu.staging.json"]
    assert staging["format_descriptor"] == {"kind": "opaque_bytes"}
    assert staging["preservation"] == "derived_with_authority"
    assert staging["probe_binding"]["runtime_status"] == "not_runtime_verified"
    cache = leaf(value, "yichen.maintenance", "check-cache-staging")
    assert cache["parent"] == "check-cache"
    assert cache["root_binding"]["paths"] == ["dependency-check.staging.json"]
    assert cache["format_descriptor"] == {"kind": "opaque_bytes"}
    assert cache["preservation"] == "derived_with_authority"


def test_project_directory_records_limit_and_retirement_have_owner_bindings():
    value = catalog()
    CHECKER.validate_catalog_coverage(CHECKER.validate_persistent_catalog(value))
    directory = leaf(value, "yichen.conversation_framework", "directory-and-permissions")
    grants = leaf(value, "yichen.conversation_framework", "project-directory-grants")
    assert {"s0378", "s0565", "s0566"} <= set(directory["codec_bindings"])
    assert "s0566" in directory["writer_bindings"] and "s0566" in grants["writer_bindings"]
    sources = [row for row in value["source_bindings"] if row["source_id"] in {"s0378", "s0565", "s0566"}]
    assert len(sources) == 3
    assert CHECKER.catalog_source_snapshots({"source_bindings": sources}) == {
        row["source_id"]: {"sha256": row["sha256"]} for row in sources
    }


def test_optional_snapshot_capture_starts_after_primary_recheck_and_defers_to_backend_creation():
    main = (ROOT / "apps/yichen-desktop/src-tauri/src/main.rs").read_text(encoding="utf-8")
    primary = main.index("InstallationInstanceAcquire::Primary(guard)")
    recheck = main.index("activation::recheck_startup(&executable, &startup)", primary)
    capture = main.index("dependencies::begin_capture_startup(&startup)", recheck)
    backend = main.index(".with_startup_dependency_capture(dependency_snapshot)", capture)
    assert primary < recheck < capture < backend
    assert main.count("dependencies::begin_capture_startup(&startup)") == 1
    assert "dependencies::capture_startup(&startup)" not in main
    beichen = (ROOT / "apps/yichen-desktop/src-tauri/src/beichen.rs").read_text(encoding="utf-8")
    assert beichen.count("let config = if let Some(snapshot) = self.dependency_snapshot_for_backend()") == 2
    assert "dependency_snapshot.for_backend()" not in main


@pytest.mark.parametrize("owner_id,leaf_id", [
    ("yichen.conversation_framework", "compaction-preference"),
    ("yichen.llm_workbench", "child-model-notes"),
    ("yichen.diagnostics", "workbench-support-log"),
])
def test_new_owner_cannot_be_erased_by_refreshing_only_source_digests(owner_id, leaf_id):
    value = catalog()
    owner = next(owner for owner in value["owners"] if owner["owner"] == owner_id)
    owner["leaves"].remove(leaf(value, owner_id, leaf_id))
    with pytest.raises(ValueError, match="owner/leaf/root/codec footprint"):
        CHECKER.validate_catalog_coverage(value)


def test_reviewed_visual_helpers_and_new_preference_codecs_match_the_declared_source():
    value = catalog()
    reviewed = {"s0199", "s0369", "s0370", "s0559", "s0560", "s0561", "s0562", "s0563", "s0564"}
    sources = [source for source in value["source_bindings"] if source["source_id"] in reviewed]
    actual = CHECKER.catalog_source_snapshots({"source_bindings": sources})
    assert len(actual) == len(reviewed)
    for source in sources:
        assert actual[source["source_id"]] == {key: source[key] for key in ("sha256", "value") if key in source}
    visual = next(source for source in sources if source["source_id"] == "s0199")
    assert {"parseConversationBubbleColors", "parseHexColor", "ConversationBubbleColors",
            "previousQionghuaWhiteColors", "qionghuaBeforeChromeRefinement"} <= set(visual["selector"].split(":", 2)[2].split(","))
    themes = next(source for source in sources if source["source_id"] == "s0370")
    assert {"surfacePalette", "relativeLuminance", "resolveConversationBubbleColors"} <= set(themes["selector"].split(":", 2)[2].split(","))


def test_catalog_reports_every_changed_source_in_one_failed_gate(monkeypatch):
    value = catalog()
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in value["source_bindings"]}
    changed = ("s0310", "s0377", "s0546")
    for source_id in changed:
        snapshots[source_id]["sha256"] = "0" * 64
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == len(changed)
    for failure, source_id in zip(failures, changed):
        assert f"source codec changed: {source_id} (" in failure


@pytest.mark.parametrize("source_id,original_sha256", [
    ("s0377", "cb89110c8c7de8c0dd27a5474fe076b88f15dedc1fde91c7cea3500fb0265f13"),
    ("s0381", "c02abf7cf459e29920d2c6b65bf4c71e33bebdcf375463363fddaf2bb80e7687"),
    ("s0386", "8df22effbc8a91164a308eb0a87ed73611fae947a91f44a97a3a3e5ec8f88074"),
    ("s0446", "9525e2e117efd77f04a9319999ab4d0904121f0bac06f48af183284d6fd353b4"),
    ("s0530", "8205ca653312abedd488bf3db26b2777e163032039436ce4cab54e0173cf3de3"),
])
def test_reverse_only_the_reviewed_local_delta_recovers_the_original_owner_source(tmp_path, source_id, original_sha256):
    path, selector = round6_source_for_inverse(source_id)
    tree = ast.parse(path.read_text(encoding="utf-8"))
    removed = []
    if source_id in {"s0377", "s0530"}:
        owner = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "NativeConversationHost")
        method = next(node for node in owner.body if isinstance(node, ast.FunctionDef)
                      and node.name == ("__init__" if source_id == "s0377" else "dispatch"))
        for node in list(method.body):
            if source_id == "s0377":
                selected = (isinstance(node, ast.ImportFrom) and node.module == "core.yichen_llm_workbench.v2.child_model_notes"
                    or isinstance(node, ast.Assign) and any(isinstance(target, ast.Attribute)
                        and target.attr in {"_child_model_notes", "_compaction_preference"} for target in node.targets))
            else:
                selected = isinstance(node, ast.If) and ast.unparse(node.test) == "operation in COMPACTION_PREFERENCE_OPERATIONS"
            if selected:
                method.body.remove(node)
                removed.append(node)
        assert len(removed) == (3 if source_id == "s0377" else 1)
    elif source_id == "s0381":
        owner = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "ConversationFramework")
        method = next(node for node in owner.body if isinstance(node, ast.FunctionDef) and node.name == "__init__")
        for node in list(method.body):
            if isinstance(node, ast.AnnAssign) and isinstance(node.target, ast.Attribute) and node.target.attr == "_steer_submissions":
                method.body.remove(node)
                removed.append(node)
        assert len(removed) == 1
    elif source_id == "s0446":
        owner = next(node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == "ScheduleControl")
        method = next(node for node in owner.body if isinstance(node, ast.FunctionDef) and node.name == "model_control")
        branches = [node for node in ast.walk(method)
                    if isinstance(node, ast.If) and ast.unparse(node.test) == "isinstance(request, TimerPage)"]
        assert len(branches) == 1
        original_body = []
        for node in branches[0].body:
            if isinstance(node, ast.Assign) and any(isinstance(target, ast.Name) and target.id == "result" for target in node.targets):
                original_body.append(ast.Return(value=node.value))
                removed.append("response-local")
            elif isinstance(node, ast.If) and ast.unparse(node.test) == "isinstance(source, WorkbenchScheduleSource)":
                removed.append("current-target-and-time")
            elif isinstance(node, ast.Return) and isinstance(node.value, ast.Name) and node.value.id == "result":
                removed.append("response-return")
            else:
                original_body.append(node)
        branches[0].body = original_body
        assert len(removed) == 3
    else:
        class BeforeClipboardName(ast.NodeTransformer):
            def visit_AnnAssign(self, node):
                if isinstance(node.target, ast.Name) and node.target.id == "clipboard_name":
                    removed.append("field")
                    return None
                return self.generic_visit(node)

            def visit_FunctionDef(self, node):
                if node.name == "name" and any(isinstance(item, ast.Attribute) and item.attr == "clipboard_name" for item in ast.walk(node)):
                    removed.append("name")
                    return None
                if node.name == "inspect":
                    assert [arg.arg for arg in node.args.kwonlyargs] == ["clipboard_name"]
                    node.args.kwonlyargs = []
                    node.args.kw_defaults = []
                return self.generic_visit(node)

            def visit_If(self, node):
                if any((isinstance(item, ast.Name) and item.id == "clipboard_name")
                       or (isinstance(item, ast.Attribute) and item.attr == "clipboard_name") for item in ast.walk(node.test)):
                    removed.append("validation")
                    return None
                return self.generic_visit(node)

            def visit_Call(self, node):
                if (isinstance(node.func, ast.Name) and node.func.id == "cls" and len(node.args) == 4
                        and isinstance(node.args[-1], ast.Name) and node.args[-1].id == "clipboard_name"):
                    node.args.pop()
                    removed.append("constructor")
                return self.generic_visit(node)

            def visit_Attribute(self, node):
                if isinstance(node.value, ast.Name) and node.value.id == "selected" and node.attr == "name":
                    node.value.id = "source"
                    removed.append("record-name")
                return node

        BeforeClipboardName().visit(tree)
        assert sorted(removed) == ["constructor", "field", "name", "record-name", "validation", "validation"]
    scratch = tmp_path / "reviewed_source.py"
    scratch.write_text(ast.unparse(tree), encoding="utf-8")
    assert CHECKER.source_snapshot(scratch, selector) == {"sha256": original_sha256}


def test_missing_and_nonempty_compaction_preference_cold_read_without_rewriting(tmp_path):
    path = tmp_path / "interactive-compaction.v1.json"
    assert CompactionPreference(tmp_path).dispatch(GET_COMPACTION_PREFERENCE, {}) == {"retain_percent": 15, "revision": 0}
    assert not path.exists()
    original = b'{ "retain_percent": 27, "revision": 8 }\n'
    path.write_bytes(original)
    owner = CompactionPreference(tmp_path)
    assert owner.dispatch(GET_COMPACTION_PREFERENCE, {}) == {"retain_percent": 27, "revision": 8}
    assert path.read_bytes() == original
    with pytest.raises(FrameworkError, match="compaction_preference_conflict"):
        owner.dispatch(SET_COMPACTION_PREFERENCE, {"retain_percent": 30, "expected_revision": 7})
    assert path.read_bytes() == original
    changed = owner.dispatch(SET_COMPACTION_PREFERENCE, {"retain_percent": 30, "expected_revision": 8})
    assert changed == {"retain_percent": 30, "revision": 9}
    assert CompactionPreference(tmp_path).dispatch(GET_COMPACTION_PREFERENCE, {}) == changed


def test_log_delta_only_classifies_two_new_compaction_operations_without_changing_v1_codec(tmp_path):
    path, selector = round6_source_for_inverse("s0359")
    text = path.read_text(encoding="utf-8")
    for operation in ("get", "set"):
        addition = f'            | "conversation.framework.compaction.preferences.{operation}"\n'
        assert text.count(addition) == 1
        text = text.replace(addition, "")
    original = tmp_path / "support_log.rs"
    original.write_text(text, encoding="utf-8")
    assert CHECKER.source_snapshot(original, selector) == {
        "sha256": "be95be7fe088d5b7436ad1d94249c10b1616242d0e0c26dd58b99f4d0c4f4e4d",
    }


def test_malformed_compaction_preference_is_not_reset_or_overwritten(tmp_path):
    path = tmp_path / "interactive-compaction.v1.json"
    original = b'{"retain_percent":27,"revision":8,"unrecognized":true}'
    path.write_bytes(original)
    owner = CompactionPreference(tmp_path)
    assert owner.retain_percent() == 15
    with pytest.raises(FrameworkError, match="compaction_preference_unavailable"):
        owner.dispatch(SET_COMPACTION_PREFERENCE, {"retain_percent": 30, "expected_revision": 8})
    assert path.read_bytes() == original


def test_legacy_notes_without_enabled_cold_read_and_failed_save_preserve_bytes(tmp_path, monkeypatch):
    from core.yichen_llm_workbench.v2 import config

    ref = provider_model_option_ref("synthetic_channel", "synthetic_model")
    path = tmp_path / "v2_control/child_model_notes.json"
    path.parent.mkdir()
    original = json.dumps({"schema_version": "1.0", "revision": 6, "notes": {ref: "Original note"}}, indent=2).encode()
    path.write_bytes(original)
    owner = ChildModelNotesAuthority(tmp_path)
    assert owner.snapshot() == {"revision": 6, "enabled": True, "notes": {ref: "Original note"}}
    assert path.read_bytes() == original
    updated = owner.replace(SetChildModelNotes(expected_revision=6, notes={ref: "Original note"}, enabled=False), available_refs=None)
    assert ChildModelNotesAuthority(tmp_path).snapshot() == updated
    assert updated == {"revision": 7, "enabled": False, "notes": {ref: "Original note"}}
    before_failure = path.read_bytes()

    def fail_replace(*_):
        raise PermissionError("synthetic atomic replace failure")

    monkeypatch.setattr(config.os, "replace", fail_replace)
    with pytest.raises(ConfigError):
        owner.replace(SetChildModelNotes(expected_revision=7, notes={ref: "Original note"}, enabled=True), available_refs=None)
    assert path.read_bytes() == before_failure
    assert ChildModelNotesAuthority(tmp_path).snapshot() == updated
    assert list(path.parent.glob(".child_model_notes.json.*.tmp")) == []


@pytest.mark.parametrize("backend", ["local_no_api", "deepseek_api"])
def test_search_legacy_reads_and_failed_v2_conversion_preserve_the_original(tmp_path, monkeypatch, backend):
    from core.llm_core import search_channels

    path = tmp_path / "search_channels.json"
    original = json.dumps({"schema_version": "1.0", "revision": 22, "backend": backend,
                           "default_limit": 7, "request_timeout_seconds": 12.5,
                           "api_key": "synthetic-old-key", "credential_generation": 4, "routing_generation": 2}).encode()
    path.write_bytes(original)
    owner = BeichenSearchChannels(path)
    old = owner.snapshot()
    assert old["primary"] == {"beichen": backend, "workbench": backend}
    assert path.read_bytes() == original
    request = {"mutation_kind": "update_channel", "expected_revision": 22,
               "channel_id": "deepseek_api", "enabled": True, "default_limit": 9, "request_timeout_seconds": 40.0}

    def fail_replace(*_):
        raise PermissionError("synthetic replace failure")

    with monkeypatch.context() as patch:
        patch.setattr(search_channels.os, "replace", fail_replace)
        with pytest.raises(SearchChannelError) as failure:
            owner.apply(request)
        assert failure.value.code == "hub.search.configuration_write_failed"
    assert path.read_bytes() == original
    assert BeichenSearchChannels(path).snapshot() == old
    assert list(tmp_path.glob(".search-channels-*.tmp")) == []
    changed = owner.apply(request)
    wire = json.loads(path.read_bytes())
    assert wire["schema_version"] == "2.0"
    assert wire["channels"]["deepseek_api"]["api_key"] == "synthetic-old-key"
    assert wire["channels"]["deepseek_api"]["credential_generation"] == 4
    assert BeichenSearchChannels(path).snapshot() == changed
    before_read = path.read_bytes()
    # This is the retained V1 codec, not acceptance by an exact sealed predecessor executable.
    with pytest.raises(ValidationError):
        _SearchSettings.model_validate(wire)
    assert path.read_bytes() == before_read
    assert "synthetic-old-key" not in json.dumps(changed)


def test_original_attachment_record_and_new_clipboard_name_share_the_same_durable_shape(tmp_path):
    import hashlib

    root = tmp_path / "attachments"
    conversation, old_id, new_id = uuid4().hex, uuid4().hex, uuid4().hex
    content = b"synthetic original attachment"
    copies = root / "copies" / conversation
    copies.mkdir(parents=True)
    (copies / old_id).write_bytes(content)
    record = {"id": old_id, "selection_id": "old-native-proof", "name": "original.txt", "size": len(content),
              "kind": "copy", "sha256": hashlib.sha256(content).hexdigest()}
    history = ConversationHistory(root / "records")
    try:
        history.create(conversation)
        history.append(conversation, event_id=old_id, kind="attachment.added", payload=record, expected_sequence=0)
    finally:
        history.close()
    events = root / "records" / conversation / "events.jsonl"
    original = events.read_bytes()
    selected_path = tmp_path / "opaque-capture.bin"
    selected_path.write_bytes(b"synthetic image bytes")

    def open_owner():
        return ConversationAttachments(root, authorize=lambda *_: True,
            resolve_selection=lambda *_: SelectedFile.inspect(selected_path, clipboard_name="clipboard.png"),
            existing_access=lambda *_: False)

    owner = open_owner()
    try:
        assert owner.list(conversation) == ({"id": old_id, "name": "original.txt", "size": len(content), "kind": "copy"},)
        assert owner.read(conversation, old_id) == content
        assert events.read_bytes() == original
        current = owner.add(conversation, request_id=new_id, selection_id="new-native-proof")
        assert current["name"] == "clipboard.png"
    finally:
        owner.close()
    persisted = [json.loads(line) for line in events.read_bytes().splitlines()]
    assert events.read_bytes().startswith(original)
    assert set(persisted[-1]["payload"]) == set(record)
    owner = open_owner()
    try:
        assert owner.read(conversation, old_id) == content
        assert owner.read(conversation, new_id) == selected_path.read_bytes()
        owner.remove(conversation, attachment_id=new_id, request_id=uuid4().hex)
        assert selected_path.is_file()
    finally:
        owner.close()
