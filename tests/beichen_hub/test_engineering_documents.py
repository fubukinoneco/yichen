from __future__ import annotations

import hashlib
import os
import threading
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
from types import SimpleNamespace

import jsonschema
import pytest

from core.beichen_hub import ControlMode, EngineeringCapabilityProvider, EngineeringConfig, ToolCallItem, ToolExecutionStatus
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.capabilities import GovernanceCallerBinding
from core.beichen_hub.capabilities.engineering import filesystem
from core.beichen_hub.capabilities.engineering.scope import EngineeringScopeResolver
from core.beichen_hub.errors import (
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_HASH_MISMATCH,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_NOT_FOUND,
    HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
    HUB_ENGINEERING_REPARSE_POINT_DENIED,
    HUB_ENGINEERING_REPLACEMENT_MISMATCH,
    HUB_ENGINEERING_WRITE_LIMIT_EXCEEDED,
    HubRuntimeError,
)
from core.beichen_hub.governance import HardPermission

from .test_capability_executor import setup_executor


def _provider(tmp_path, *, name="profile", config=None, additional_roots=None, verbatim=False):
    root = tmp_path / name
    root.mkdir(exist_ok=True)
    documents = root / "documents"
    documents.mkdir(exist_ok=True)
    configured = ("\\\\?\\" if verbatim else "") + str(root)
    provider = EngineeringCapabilityProvider(
        config=config or EngineeringConfig(),
        project_root=configured, workspace_root=configured, additional_roots=additional_roots,
    )
    if verbatim:
        assert str(provider.files.resolver.workspace_root).startswith("\\\\?\\")
    return root, provider


def _read(provider, path="notes.md"):
    return provider.documents.read_text(path=path, control_mode=ControlMode.WORKSPACE)


def test_public_document_contract_requires_read_revision_and_retains_old_tools(tmp_path):
    root, provider = _provider(tmp_path)
    (root / "documents/notes.md").write_bytes(b"alpha alpha\r\n")
    registrations = {item.definition.llm_name: item for item in provider.load()}
    context = SimpleNamespace(control_mode=ControlMode.WORKSPACE)
    read = registrations["engineering_documents_read_text"].handler.execute({"path": "notes.md"}, context)
    assert read == {
        "path": "notes.md", "content": "alpha alpha\r\n", "size_bytes": 13,
        "revision": hashlib.sha256(b"alpha alpha\r\n").hexdigest(),
    }
    for operation in ("replace_text", "append_text"):
        definition = registrations[f"engineering_documents_{operation}"].definition
        assert definition.canonical_action_ref == "workspace.write"
        assert "expected_revision" in definition.input_schema["required"]
        with pytest.raises(jsonschema.ValidationError):
            jsonschema.validate({"path": "notes.md"}, definition.input_schema)
    assert "expected_revision" not in registrations["engineering_fs_write_text"].definition.input_schema["properties"]
    assert "expected_sha256" not in registrations["engineering_fs_replace_text"].definition.input_schema["properties"]
    # Direct service calls below are trusted owner unit tests. Public handlers
    # require the original executor request and a bound resource policy.
    appended = provider.documents.append_text(path="notes.md", expected_revision=read["revision"],
        content="tail\r\n", control_mode=ControlMode.WORKSPACE)
    assert appended["revision"] == hashlib.sha256(b"alpha alpha\r\ntail\r\n").hexdigest()
    replaced = provider.documents.replace_text(path="notes.md", expected_revision=appended["revision"],
        replacements=[{"old": "tail", "new": "end", "expected_count": 1}], control_mode=ControlMode.WORKSPACE)
    assert replaced["revision"] == hashlib.sha256(b"alpha alpha\r\nend\r\n").hexdigest()


@pytest.mark.skipif(os.name != "nt", reason="requires a real Windows local drive")
def test_registered_document_save_accepts_native_managed_root(tmp_path):
    root, provider = _provider(tmp_path, verbatim=True)
    relative = "q6/d.txt"
    path = root / "documents" / relative
    path.parent.mkdir()
    original = b"\xef\xbb\xbfheader\r\nstate=before\r\nfooter\r\n"
    path.write_bytes(original)

    principal = "PID_FIXTURE_DOCUMENT"
    policy = BeichenAuthorizationCapabilityPolicy(effect_authorizer=lambda binding, permission: (
        binding.principal_id == principal and permission == HardPermission.WORKSPACE_WRITE
    ))
    provider.bind_resource_policy(policy)
    registry, executor, _, catalog, context = setup_executor(tmp_path, provider.load(), policy=policy)
    allowed = replace(context, governance_caller_binding=GovernanceCallerBinding(
        run_id=context.run_id, principal_id=principal, permission_group_id="PGR_FIXTURE_DOCUMENT",
        governance_revision=1,
    ))

    def call(operation, context=allowed, **arguments):
        item = ToolCallItem(tool_name=f"engineering_documents_{operation}", arguments={"path": relative, **arguments})
        return executor.execute_ordered([item], catalog=catalog, context=context).results[0]

    try:
        read = call("read_text")
        assert read.status == ToolExecutionStatus.SUCCEEDED
        assert read.output["content"] == original.decode("utf-8-sig")
        assert read.output["revision"] == hashlib.sha256(original).hexdigest()
        edit = {"expected_revision": read.output["revision"], "replacements": [
            {"old": "state=before", "new": "state=after", "expected_count": 1},
        ]}
        denied = call("replace_text", context=context, **edit)
        assert denied.status == ToolExecutionStatus.DENIED
        assert denied.error_code == "beichen_governance_authorization_unavailable"
        assert path.read_bytes() == original

        saved = call("replace_text", **edit)
        assert saved.status == ToolExecutionStatus.SUCCEEDED, (saved.error_code, saved.error_message)
        updated = original.replace(b"state=before", b"state=after")
        assert path.read_bytes() == updated
        assert saved.output == {
            "path": relative, "replacements": [{"replacement_index": 0, "count": 1}],
            "revision": hashlib.sha256(updated).hexdigest(), "size_bytes": len(updated),
        }
        assert call("replace_text", **edit).error_code == HUB_ENGINEERING_HASH_MISMATCH
        assert path.read_bytes() == updated
        assert not list(path.parent.glob("*.tmp"))
    finally:
        executor.stop()
        registry.stop()


@pytest.mark.parametrize("verbatim", [False, pytest.param(True, marks=pytest.mark.skipif(
    os.name != "nt", reason="requires a real Windows verbatim root"))], ids=["ordinary", "windows-verbatim"])
def test_replace_then_append_preserve_bom_and_newlines_and_reject_stale_revision(tmp_path, verbatim):
    root, provider = _provider(tmp_path, verbatim=verbatim)
    path = root / "documents/notes.md"
    original = b"\xef\xbb\xbfalpha alpha\r\nbeta\r\n"
    path.write_bytes(original)
    read = _read(provider)
    assert read["revision"] == hashlib.sha256(original).hexdigest()
    assert read["content"] == "alpha alpha\r\nbeta\r\n"
    with provider.files.resolver.operation(SimpleNamespace(is_cancelled=lambda: False)):
        with pytest.raises(HubRuntimeError) as denied:
            provider.documents.append_text(path="notes.md", expected_revision=read["revision"],
                                           content="refused", control_mode=ControlMode.WORKSPACE)
    assert denied.value.code == "HUB-ENGINEERING-RESOURCE-AUTHORIZATION-UNAVAILABLE"
    assert path.read_bytes() == original
    with pytest.raises(HubRuntimeError) as captured:
        provider.documents.replace_text(
            path="notes.md", expected_revision=read["revision"],
            replacements=[{"old": "alpha", "new": "x", "expected_count": 1}],
            control_mode=ControlMode.WORKSPACE,
        )
    assert captured.value.code == HUB_ENGINEERING_REPLACEMENT_MISMATCH
    assert path.read_bytes() == original
    replaced = provider.documents.replace_text(
        path="notes.md", expected_revision=read["revision"],
        replacements=[{"old": "alpha", "new": "x", "expected_count": 2}],
        control_mode=ControlMode.WORKSPACE,
    )
    after_replace = b"\xef\xbb\xbfx x\r\nbeta\r\n"
    assert path.read_bytes() == after_replace
    assert replaced["revision"] == hashlib.sha256(after_replace).hexdigest()
    with pytest.raises(HubRuntimeError) as captured:
        provider.documents.append_text(
            path="notes.md", expected_revision=read["revision"], content="stale",
            control_mode=ControlMode.WORKSPACE,
        )
    assert captured.value.code == HUB_ENGINEERING_HASH_MISMATCH
    assert path.read_bytes() == after_replace
    reread = _read(provider)
    appended = provider.documents.append_text(
        path="notes.md", expected_revision=reread["revision"], content="gamma\r\n",
        control_mode=ControlMode.WORKSPACE,
    )
    assert path.read_bytes() == after_replace + b"gamma\r\n"
    assert appended["revision"] == _read(provider)["revision"]


@pytest.mark.skipif(os.name != "nt", reason="requires a real Windows verbatim root")
def test_managed_verbatim_atomic_write_keeps_public_absolute_paths_rejected(tmp_path):
    root, provider = _provider(tmp_path, verbatim=True)
    path = root / "notes.txt"
    path.write_bytes(b"original\n")
    mode = ControlMode.PROJECT
    absolute = str(provider.files.resolver.project_root / "notes.txt")
    with pytest.raises(HubRuntimeError) as denied:
        provider.files.write_text(path=absolute, content="refused", expected_sha256=None,
                                  create_parents=False, control_mode=mode)
    assert denied.value.code == HUB_ENGINEERING_PATH_INVALID
    assert path.read_bytes() == b"original\n"
    revision = hashlib.sha256(b"original\n").hexdigest()
    provider.files.write_text(path="notes.txt", content="updated\n", expected_sha256=revision,
                              create_parents=False, control_mode=mode)
    assert path.read_bytes() == b"updated\n"
    assert list(root.glob(".notes.txt.*.tmp")) == []


def test_revision_and_size_come_from_the_same_snapshot_not_a_later_path_read(tmp_path, monkeypatch):
    root, provider = _provider(tmp_path)
    path = root / "documents/notes.md"
    original = b"original snapshot\r\n"
    newer = b"externally changed\r\nlonger\r\n"
    path.write_bytes(original)
    original_read = provider.files._read_file_bytes

    def change_after_read(target, max_bytes):
        raw = original_read(target, max_bytes)
        path.write_bytes(newer)
        return raw

    with monkeypatch.context() as patch:
        patch.setattr(provider.files, "_read_file_bytes", change_after_read)
        read = _read(provider)
    assert read["content"] == original.decode("utf-8")
    assert read["size_bytes"] == len(original)
    assert read["revision"] == hashlib.sha256(original).hexdigest()
    with pytest.raises(HubRuntimeError) as captured:
        provider.documents.replace_text(
            path="notes.md", expected_revision=read["revision"],
            replacements=[{"old": "original", "new": "changed", "expected_count": 1}],
            control_mode=ControlMode.WORKSPACE,
        )
    assert captured.value.code == HUB_ENGINEERING_HASH_MISMATCH
    assert path.read_bytes() == newer


@pytest.mark.parametrize("first_operation", ["document_append", "legacy_write", "legacy_replace"])
def test_one_owner_serializes_same_revision_writes_across_service_instances(tmp_path, monkeypatch, first_operation):
    root, first = _provider(tmp_path)
    _, second = _provider(tmp_path)
    path = root / "documents/notes.md"
    path.write_bytes(b"original\n")
    revision = _read(first)["revision"]
    replacing = threading.Event()
    release = threading.Event()
    second_prepared = threading.Event()
    original_replace = filesystem.os.replace
    original_second_atomic = second.files._atomic_write

    def held_replace(source, destination):
        owner_lock, _ = filesystem._WRITE_LOCKS[os.path.normcase(str(destination))]
        assert owner_lock.locked()
        if threading.current_thread().name.startswith("document-first"):
            replacing.set()
            assert release.wait(10), "test did not release the first owner write"
        return original_replace(source, destination)

    def second_atomic(*args, **kwargs):
        second_prepared.set()
        return original_second_atomic(*args, **kwargs)

    monkeypatch.setattr(filesystem.os, "replace", held_replace)
    monkeypatch.setattr(second.files, "_atomic_write", second_atomic)

    def mutate_first():
        if first_operation == "legacy_write":
            return first.files.write_text_current(
                path="documents/notes.md", content="first\n", create_parents=False,
                control_mode=ControlMode.WORKSPACE,
            )
        if first_operation == "legacy_replace":
            return first.files.replace_text_current(
                path="documents/notes.md",
                replacements=[{"old": "original", "new": "first", "expected_count": 1}],
                control_mode=ControlMode.WORKSPACE,
            )
        return first.documents.append_text(
            path="notes.md", expected_revision=revision, content="first\n",
            control_mode=ControlMode.WORKSPACE,
        )

    with ThreadPoolExecutor(max_workers=1, thread_name_prefix="document-first") as first_pool:
        with ThreadPoolExecutor(max_workers=1, thread_name_prefix="document-second") as second_pool:
            first_future = first_pool.submit(mutate_first)
            try:
                assert replacing.wait(10)
                other = root / "documents/other.md"
                other.write_bytes(b"independent")
                second.documents.append_text(
                    path="other.md", expected_revision=_read(second, "other.md")["revision"],
                    content=" path", control_mode=ControlMode.WORKSPACE,
                )
                assert other.read_bytes() == b"independent path"
                second_future = second_pool.submit(
                    second.documents.append_text,
                    path="notes.md", expected_revision=revision, content="second\n",
                    control_mode=ControlMode.WORKSPACE,
                )
                assert second_prepared.wait(10)
                # The second save reached the owner while the first still
                # holds its final comparison/replace transaction.
                release.set()
                first_result = first_future.result(timeout=10)
                with pytest.raises(HubRuntimeError) as captured:
                    second_future.result(timeout=10)
                assert captured.value.code == HUB_ENGINEERING_HASH_MISMATCH
                assert first_result["sha256" if first_operation.startswith("legacy") else "revision"] == hashlib.sha256(path.read_bytes()).hexdigest()
            finally:
                release.set()
    assert b"second" not in path.read_bytes()
    assert not list((root / "documents").glob("*.tmp"))
    assert filesystem._WRITE_LOCKS == {}


def test_document_root_uses_current_profile_not_cwd_or_granted_attachment_roots(tmp_path, monkeypatch):
    bob, bob_provider = _provider(tmp_path, name="bob")
    (bob / "documents/notes.md").write_bytes(b"bob private\n")
    alice, provider = _provider(tmp_path, name="alice", additional_roots=lambda: [str(bob)])
    (alice / "documents/notes.md").write_bytes(b"alice private\n")
    monkeypatch.chdir(bob)
    assert _read(provider)["content"] == "alice private\n"
    for escaped in (str(bob / "documents/notes.md"), "../../bob/documents/notes.md", "../notes.md"):
        with pytest.raises(HubRuntimeError) as captured:
            provider.documents.read_text(path=escaped, control_mode=ControlMode.WORKSPACE)
        assert captured.value.code == HUB_ENGINEERING_PATH_INVALID
        with pytest.raises(HubRuntimeError):
            provider.documents.append_text(
                path=escaped, expected_revision=_read(bob_provider)["revision"], content="changed",
                control_mode=ControlMode.WORKSPACE,
            )
    assert (bob / "documents/notes.md").read_bytes() == b"bob private\n"
    assert _read(provider)["content"] == "alice private\n"


@pytest.mark.parametrize("path", ["/absolute.txt", "C:\\Windows\\notes.txt", "\\\\host\\share\\notes.md", "../notes.md", "folder/../../notes.md", "notes.md:alternate", "NUL.txt", "folder/notes.md."])
def test_document_relative_paths_refuse_unsafe_aliases(tmp_path, path):
    _, provider = _provider(tmp_path)
    with pytest.raises(HubRuntimeError) as captured:
        provider.documents.read_text(path=path, control_mode=ControlMode.PROJECT)
    assert captured.value.code == HUB_ENGINEERING_PATH_INVALID


def test_documents_refuse_reparse_and_hard_linked_files(tmp_path, monkeypatch):
    root, provider = _provider(tmp_path)
    documents = root / "documents"
    (documents / "linked").mkdir()
    (documents / "linked/notes.md").write_bytes(b"private")
    with monkeypatch.context() as patch:
        patch.setattr(EngineeringScopeResolver, "_is_reparse_point", staticmethod(lambda path: path.name == "linked"))
        for operation in ("read", "append", "replace"):
            with pytest.raises(HubRuntimeError) as captured:
                if operation == "read":
                    _read(provider, "linked/notes.md")
                elif operation == "append":
                    provider.documents.append_text(path="linked/notes.md", expected_revision="0" * 64, content="x", control_mode=ControlMode.WORKSPACE)
                else:
                    provider.documents.replace_text(path="linked/notes.md", expected_revision="0" * 64, replacements=[], control_mode=ControlMode.WORKSPACE)
            assert captured.value.code == HUB_ENGINEERING_REPARSE_POINT_DENIED
    outside = tmp_path / "other-profile-private.md"
    outside.write_bytes(b"other profile")
    os.link(outside, documents / "hard.md")
    with pytest.raises(HubRuntimeError) as captured:
        _read(provider, "hard.md")
    assert captured.value.code == HUB_ENGINEERING_PATH_INVALID
    assert outside.read_bytes() == b"other profile"


def test_complete_documents_enforce_byte_limits_and_refuse_binary_or_missing_files(tmp_path):
    root, provider = _provider(tmp_path, config=EngineeringConfig(max_read_bytes=1024, max_write_bytes=1024))
    path = root / "documents/notes.md"
    oversized = b"x" * 1025
    path.write_bytes(oversized)
    for operation in ("read", "append", "replace"):
        with pytest.raises(HubRuntimeError) as captured:
            if operation == "read":
                _read(provider)
            elif operation == "append":
                provider.documents.append_text(path="notes.md", expected_revision=hashlib.sha256(oversized).hexdigest(), content="x", control_mode=ControlMode.WORKSPACE)
            else:
                provider.documents.replace_text(path="notes.md", expected_revision=hashlib.sha256(oversized).hexdigest(), replacements=[{"old": "x", "new": "y", "expected_count": 1025}], control_mode=ControlMode.WORKSPACE)
        assert captured.value.code == HUB_ENGINEERING_READ_LIMIT_EXCEEDED
        assert path.read_bytes() == oversized
    path.write_bytes(b"x" * 1000)
    revision = _read(provider)["revision"]
    for operation in ("append", "replace"):
        with pytest.raises(HubRuntimeError) as captured:
            if operation == "append":
                provider.documents.append_text(path="notes.md", expected_revision=revision, content="\u4e2d" * 9, control_mode=ControlMode.WORKSPACE)
            else:
                provider.documents.replace_text(path="notes.md", expected_revision=revision, replacements=[{"old": "x", "new": "xx", "expected_count": 1000}], control_mode=ControlMode.WORKSPACE)
        assert captured.value.code == HUB_ENGINEERING_WRITE_LIMIT_EXCEEDED
        assert path.read_bytes() == b"x" * 1000
    for binary in (b"invalid \xff", b"binary\x00tail"):
        path.write_bytes(binary)
        with pytest.raises(HubRuntimeError) as captured:
            _read(provider)
        assert captured.value.code == HUB_ENGINEERING_BINARY_FILE_DENIED
    with pytest.raises(HubRuntimeError) as captured:
        provider.documents.append_text(path="missing.md", expected_revision=revision, content="x", control_mode=ControlMode.WORKSPACE)
    assert captured.value.code == HUB_ENGINEERING_PATH_NOT_FOUND
    assert not (root / "documents/missing.md").exists()


def test_final_document_comparison_remains_bounded_if_an_external_file_grows(tmp_path, monkeypatch):
    root, provider = _provider(tmp_path, config=EngineeringConfig(max_read_bytes=1024))
    path = root / "documents/notes.md"
    path.write_bytes(b"original")
    revision = _read(provider)["revision"]
    atomic_write = provider.files._atomic_write

    def grow_before_final_comparison(*args, **kwargs):
        path.write_bytes(b"external" * 200)
        return atomic_write(*args, **kwargs)

    monkeypatch.setattr(provider.files, "_atomic_write", grow_before_final_comparison)
    with pytest.raises(HubRuntimeError) as captured:
        provider.documents.append_text(path="notes.md", expected_revision=revision, content="x", control_mode=ControlMode.WORKSPACE)
    assert captured.value.code == HUB_ENGINEERING_READ_LIMIT_EXCEEDED
    assert path.read_bytes() == b"external" * 200
    assert filesystem._WRITE_LOCKS == {}
    assert not list((root / "documents").glob("*.tmp"))
