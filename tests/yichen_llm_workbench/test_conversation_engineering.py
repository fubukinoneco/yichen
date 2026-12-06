from __future__ import annotations

from concurrent.futures import Future
from contextlib import contextmanager, nullcontext
from dataclasses import replace
from pathlib import Path, PureWindowsPath
from types import SimpleNamespace
from uuid import uuid4
import os
from base64 import b64decode
import subprocess
from time import monotonic, time_ns
import zipfile

import pytest

from core.conversation_framework import FRAMEWORK_OPERATIONS, FrameworkError, engineering, engineering_commands, engineering_files
from core.conversation_framework.additional_directories import LIST_ADDITIONAL_DIRECTORIES, REVOKE_ADDITIONAL_DIRECTORY
from core.conversation_framework.engineering import EngineeringEffects
from core.conversation_framework.engineering_commands import (
    CODEX_COMMIT, HELPER_NAME, HELPER_VERSION, PROTOCOL, SandboxedCommands, _load_installation,
)
from core.conversation_framework.engineering_files import (
    EngineeringBackups, ProjectFiles, file_digest, inspect_target, target_file_identity,
)
from core.conversation_framework.engineering_recovery import EXPORT_BACKUP, LIST_BACKUPS
from core.conversation_framework.engineering_tools import (
    BROWSER_OBSERVE_REF, BROWSER_PAGE_OFFER_REF, ENGINEERING_TOOLS, RUN_COMMAND_REF,
    EngineeringRestored, EngineeringUnavailable,
    run_engineering_effect,
)
from core.conversation_framework.native_host import (
    ATTACHMENT_PICKER_ROUTE, NATIVE_CALLBACK, NATIVE_DIALOG_ROUTE, NATIVE_OPERATIONS, NATIVE_ROUTE, NativeConversationHost,
)
from core.conversation_framework.plugin_delivery import PLUGIN_REPOSITORY_RECEIPT
from core.conversation_framework.storage import canonical
from core.conversation_framework.tools import AGENT_DESCRIPTOR_REF
from core.conversation_framework.wire import ENGINEERING_COMMAND_STATUS
from core.yichen_llm_workbench.sidecar_protocol import SidecarHostGatewayError
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveApprovalRequired, InteractiveHardDenial
from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION, CONVERSATION_BROWSER_HOST_ROUTE
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState, ToolExecutionDisposition
from core.yichen_llm_workbench.v2.store.store import LedgerCorruptionError
from core.yichen_llm_workbench.v2.task_runtime_tools import CurrentToolProjector

from .test_conversation_framework import MODEL, start


REFS = {item.action: ref for ref, item in ENGINEERING_TOOLS.items()}


def _verbatim(path):
    return Path("\\\\?\\" + str(path))


def test_windows_only_verbatim_drive_spelling_compares_as_an_ordinary_drive():
    compare = engineering_files.comparison_path
    ordinary = PureWindowsPath(r"C:\parent\Long Directory")
    assert compare(PureWindowsPath(r"\\?\C:\parent\Long Directory")) == compare(ordinary)
    assert compare(PureWindowsPath(r"\\?\C:\parent\LONGDI~1")) != compare(ordinary)
    for spelling in (
        r"\\server\share\parent",
        r"\\?\UNC\server\share\parent",
        r"\\.\C:\parent",
        r"\\?\Volume{00000000-0000-0000-0000-000000000000}\parent",
    ):
        path = PureWindowsPath(spelling)
        assert compare(path) == path
        with pytest.raises(EngineeringUnavailable, match="engineering_path_unsafe"):
            engineering_files.safe_parts(spelling)
    with pytest.raises(EngineeringUnavailable, match="engineering_path_unsafe"):
        engineering_files.safe_parts(r"\\?\C:\parent")


@pytest.mark.skipif(os.name != "nt", reason="Windows native directory identity")
def test_windows_pins_both_drive_spellings_without_substituting_identity(tmp_path):
    root, different = tmp_path / "Long Directory", tmp_path / "Other Directory"
    root.mkdir()
    different.mkdir()
    opened, unrelated = root.stat(), different.stat()
    identities = []
    for path in (root, _verbatim(root)):
        with engineering_files.pinned_root(path, (opened.st_dev, opened.st_ino)) as (authority, _):
            identities.append(authority.identity_for(path))
        with pytest.raises(EngineeringUnavailable, match="engineering_path_changed"):
            with engineering_files.pinned_root(path, (unrelated.st_dev, unrelated.st_ino)):
                pytest.fail("unexpected directory identity accepted")
    assert identities[0] == identities[1]


@pytest.mark.skipif(os.name != "nt", reason="Windows handle final path")
def test_windows_pin_rejects_a_different_final_spelling_even_with_stable_identity(tmp_path, monkeypatch):
    lexical = tmp_path / "LONGDI~1"
    lexical.mkdir()
    ordinary = os.path.normcase(str(lexical))
    other_spelling = os.path.normcase(str(tmp_path / "Long Directory"))
    authority = engineering_files._PinnedDirectoryAuthority
    original = authority._windows_handle_path

    def stable_alias(handle):
        final = original(handle)
        return other_spelling if final == ordinary else final

    monkeypatch.setattr(authority, "_windows_handle_path", staticmethod(stable_alias))
    for path in (lexical, _verbatim(lexical)):
        with pytest.raises(EngineeringUnavailable, match="engineering_path_unsafe"):
            with engineering_files.pinned_root(path):
                pytest.fail("stable file identity did not prove the requested spelling")


@pytest.mark.skipif(os.name != "nt", reason="Windows junction")
def test_windows_pin_rejects_redirected_ancestor_in_both_drive_spellings(tmp_path):
    owned, junction = tmp_path / "owned", tmp_path / "junction"
    (owned / "child").mkdir(parents=True)
    result = subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(junction), str(owned)],
                            capture_output=True, timeout=5)
    if result.returncode != 0:
        pytest.skip("directory junction is unavailable")
    try:
        for path in (junction / "child", _verbatim(junction / "child")):
            with pytest.raises(LedgerCorruptionError, match="redirected|reparse point"):
                with engineering_files.pinned_root(path):
                    pytest.fail("redirected ancestor accepted")
    finally:
        junction.rmdir()


@pytest.mark.skipif(os.name != "nt", reason="Windows protected-root spelling")
@pytest.mark.parametrize("protected_verbatim", [False, True])
def test_windows_engineering_denies_protected_trees_across_drive_spellings(tmp_path, protected_verbatim):
    install = tmp_path / "install"
    data = install / "data" / "sidecars" / "llm-workbench" / "person"
    data.mkdir(parents=True)
    resources = install / "runtime" / "llm-workbench-sidecar" / "_internal"
    other_project = tmp_path / "other project"
    protected_form = _verbatim if protected_verbatim else Path
    candidate_form = Path if protected_verbatim else _verbatim
    effects = EngineeringEffects(None, SimpleNamespace(
        data_root=protected_form(data), resource_root=protected_form(resources),
    ))

    for path in (data / "file.txt", resources / "file.txt"):
        with pytest.raises(EngineeringUnavailable, match="engineering_protected_path"):
            effects._protect(candidate_form(path))
    with pytest.raises(EngineeringUnavailable, match="engineering_protected_path"):
        effects._protect(candidate_form(tmp_path), directory_request=True)
    with pytest.raises(EngineeringUnavailable, match="engineering_path_outside_grant"):
        effects._protect(candidate_form(other_project / "file.txt"), other_projects=(protected_form(other_project),))
    effects._protect(candidate_form(tmp_path / "ordinary project"), directory_request=True)


@pytest.fixture
def file_service(tmp_path):
    work = tmp_path / "project"
    work.mkdir()
    stat = work.stat()
    backup = EngineeringBackups(tmp_path / "private")
    history, project = uuid4().hex, uuid4().hex

    def files(name):
        return ProjectFiles(work, root_identity=(stat.st_dev, stat.st_ino), relative=Path(name),
                            assert_current=lambda: None, protect=lambda _: None)

    def edit(action, name, **arguments):
        path = work / name
        target = inspect_target(path)
        return files(name).edit(action, arguments, target=target,
            native_file_id=target_file_identity(path) if target is not None else None, commit_guard=nullcontext,
            backup=lambda data: backup.save(history, project, path, "attempt", data),
            restore=lambda ref: backup.load(history, project, path, ref))

    return work, files, edit, backup, history, project


def test_new_write_cas_exact_replace_backup_and_explicit_restore(file_service):
    work, files, edit, backup, history, project = file_service
    path = work / "file.txt"
    created, effect = edit("write_text", path.name, expected_sha256=None, content="one\r\ntwo\n")
    assert effect and created["created"] and not (backup.root / history).exists()
    page = files(path.name).read_text({"start_line": 2, "max_lines": 1})
    assert page["content"] == "two\n" and page["sha256"] == created["sha256"]
    original = path.read_bytes()
    with pytest.raises(EngineeringUnavailable, match="revision_conflict"):
        edit("write_text", path.name, expected_sha256="a" * 64, content="stale")
    with pytest.raises(EngineeringUnavailable, match="replacement_conflict"):
        edit("replace_text", path.name, expected_sha256=page["sha256"],
             replacements=[{"old": "one", "new": "new", "expected_count": 2}])
    edited, changed = edit("replace_text", path.name, expected_sha256=page["sha256"],
                            replacements=[{"old": "one", "new": "new", "expected_count": 1}])
    assert changed and path.read_bytes() == b"new\r\ntwo\n"
    assert backup.load(history, project, path, edited["backup_ref"]) == original
    with pytest.raises(EngineeringUnavailable, match="backup_unavailable"):
        backup.load(uuid4().hex, project, path, edited["backup_ref"])
    restored, effect = edit("restore_backup", path.name, expected_sha256=edited["sha256"],
                            backup_ref=edited["backup_ref"])
    assert effect and path.read_bytes() == original and restored["backup_ref"] != edited["backup_ref"]
    first = backup.list_for(history, project, path, limit=1, assert_current=lambda: None)
    assert len(first["backups"]) == 1 and first["next_before"] == first["backups"][0]["backup_ref"]
    second = backup.list_for(history, project, path, before=first["next_before"], limit=1, assert_current=lambda: None)
    assert len(second["backups"]) == 1 and second["next_before"] is None
    assert {row["original_sha256"] for row in (first["backups"][0], second["backups"][0])} == {
        edited["sha256"], created["sha256"]}
    assert backup.list_for(uuid4().hex, project, path, assert_current=lambda: None)["backups"] == []
    backup.delete_owned(history)
    assert not (backup.root / history).exists() and path.read_bytes() == original


def test_backup_failure_and_known_interrupted_write_restore_original(file_service, monkeypatch):
    work, _, edit, backup, history, project = file_service
    path = work / "file.txt"
    original = b"old contents"
    path.write_bytes(original)
    save = backup.save

    def deny(*_):
        raise EngineeringUnavailable("engineering_backup_failed")

    monkeypatch.setattr(backup, "save", deny)
    with pytest.raises(EngineeringUnavailable, match="backup_failed"):
        edit("write_text", path.name, expected_sha256=file_digest(original), content="must not write")
    assert path.read_bytes() == original
    monkeypatch.setattr(backup, "save", save)
    write = engineering_files._write_bytes

    def partial(handle, data):
        if data == b"interrupted":
            backup_path = next((backup.root / history).glob("*.json"))
            assert backup.load(history, project, path, backup_path.stem) == original
            handle.seek(0)
            handle.write(b"BROKEN")
            raise OSError("fixture partial write")
        return write(handle, data)

    monkeypatch.setattr(engineering_files, "_write_bytes", partial)
    with pytest.raises(EngineeringRestored, match="write_restored"):
        edit("write_text", path.name, expected_sha256=file_digest(original), content="interrupted")
    assert path.read_bytes() == original


def test_bounded_listing_search_ranges_and_zip_read_real_bytes(file_service):
    work, files, *_ = file_service
    (work / "dir").mkdir()
    (work / "dir" / "sample.txt").write_bytes(b"prefix\nPiNe needles\n")
    (work / "nontext.bin").write_bytes(b"\0\0")
    assert files(".").list_directory({"limit": 1})["next_offset"] == 1
    assert files(".").search({"pattern": "*.txt"}, text=False)["matches"] == [
        {"path": "dir/sample.txt", "kind": "file"}]
    matches = files(".").search({"text": "pine", "case_sensitive": False}, text=True)
    assert matches["matches"][0]["line_number"] == 2 and matches["skipped_large_or_binary"] == 1
    assert files("dir/sample.txt").read_text({"offset": 7})["content"] == "PiNe needles\n"
    with zipfile.ZipFile(work / "notes.zip", "w") as archive:
        archive.writestr("notes/a.txt", "from archive")
    assert files("notes.zip").zip({}, read_text=False)["entries"][0]["name"] == "notes/a.txt"
    assert files("notes.zip").zip({"member": "notes/a.txt"}, read_text=True)["content"] == "from archive"
    with zipfile.ZipFile(work / "unsafe.zip", "w") as archive:
        archive.writestr("../not-granted.txt", "unsafe")
    with pytest.raises(EngineeringUnavailable, match="unsafe"):
        files("unsafe.zip").zip({}, read_text=False)


class _Gateway:
    def __init__(self):
        self.selected = None
        self.saved = []
        self.save_status = "saved"
        self.requests = []
        self.sequence_revision = 0
        self.sequence_facts = []
        self.extra_tool_refs = ()
        self.browser_offer = None

    def request(self, *, parent_request_id, operation, payload, timeout_seconds):
        if parent_request_id == CONVERSATION_BROWSER_HOST_ROUTE:
            assert operation == BROWSER_SERVICE_HOST_OPERATION
            assert payload['conversation_scope']['owner_person_id'] == 'local-person'
            if payload['kind'] == 'sequence_engineering_observation':
                self.sequence_facts.append(payload['observation'])
                return {'state': 'observed'}
            assert payload['kind'] == 'sequence_visibility' and payload['kind_group'] == 'engineering'
            return ({'state': 'unavailable'} if self.sequence_revision is None else
                    {'state': 'current', 'availability_revision': self.sequence_revision})
        action = payload["action"]
        assert operation == NATIVE_CALLBACK
        expected_route = {
            "attachment.select": ATTACHMENT_PICKER_ROUTE,
            "directory.select": NATIVE_DIALOG_ROUTE,
            "directory.access.select": NATIVE_DIALOG_ROUTE,
        }.get(action, NATIVE_ROUTE)
        assert parent_request_id == expected_route
        self.requests.append((action, payload["payload"]))
        if action == "attachment.select":
            return {"paths": [str(self.selected)]}
        if action == "browser.close_owned":
            return {"closed": 0}
        if action == "browser.page.offer" and self.browser_offer is not None:
            return self.browser_offer(payload["payload"])
        if action in {"directory.select", "directory.access.select"}:
            return {"path": None if self.selected is None else str(self.selected)}
        if action == "engineering.backup.save":
            if self.save_status == "unknown":
                raise TimeoutError("fixture native save result unavailable")
            body = payload["payload"]
            data = b64decode(body["bytes_base64"], validate=True)
            assert file_digest(data) == body["sha256"] and "path" not in body
            self.saved.append(data)
            return {"status": self.save_status} | ({"display_name": "copy.txt", "size_bytes": len(data)}
                                                   if self.save_status == "saved" else {})
        raise AssertionError(action)


@pytest.fixture
def native(tmp_path):
    data, resources = tmp_path / "data", tmp_path / "resources"
    data.mkdir()
    resources.mkdir()
    gateway = _Gateway()
    host = NativeConversationHost(roots=SimpleNamespace(data_root=data, resource_root=resources),
        model_options=lambda: (MODEL,), tool_options=lambda: (AGENT_DESCRIPTOR_REF,
            *(ref for ref in ENGINEERING_TOOLS if ref != RUN_COMMAND_REF), *gateway.extra_tool_refs),
        gateway=gateway, enable_plugin_mcp=False)

    def invoke(operation, **arguments):
        request = {"owner_person_id": "local-person", "subject_id": "native-engineering-test",
                   "workspace_id": "workspace", "identity_epoch": "fixture", "operation": operation,
                   "payload": arguments}
        with host.invocation(request):
            if operation == "llm.interactive.model_options":
                return host.issue_binding(**arguments)
            if operation == "llm.interactive.events.read":
                return host.read_events(**arguments)
            return host.dispatch(operation, arguments)

    def session(directory, mode="full", parent=None):
        gateway.selected = directory
        if directory is not None:
            picked = invoke("conversation.framework.project.directory.select", request_id=uuid4().hex)
            project = invoke("conversation.framework.project.create", mutation_id=uuid4().hex, title="Engineering fixture",
                             directory_selection_ref=picked["directory_selection_ref"], parent_project_id=parent)["project"]
            project_id = project["project_id"]
        else:
            project_id = None
        record = invoke("conversation.framework.session.create", mutation_id=uuid4().hex, project_id=project_id,
                        title="Tool gate fixture", permission_mode=mode)["session"]
        scope = {"project_id": record["project_id"], "conversation_id": record["session"]["conversation_id"]}
        return scope, invoke("llm.interactive.model_options", **scope)

    try:
        yield host, gateway, invoke, session
    finally:
        host.close()


def test_live_native_scope_protected_paths_and_replaced_directory(native, tmp_path):
    host, _, _, session = native
    first, second = tmp_path / "first", tmp_path / "second"
    first.mkdir()
    second.mkdir()
    (first / "main.txt").write_text("first", encoding="utf-8")
    (second / "main.txt").write_text("second", encoding="utf-8")
    (first / ".git").mkdir()
    (_, binding), _ = session(first), session(second)
    read = REFS["read_text"]
    assert binding.authorize("tool", read, {"path": "main.txt"}) is True
    assert binding.authorize("tool", read, {"path": str(second / "main.txt")}) is False
    denial = binding.authorize("tool", read, {"path": ".git/config"})
    assert type(denial) is InteractiveHardDenial and denial.reason_code == "protected_path"
    assert binding.authorize("tool", read, {"path": "../second/main.txt"}) is False
    assert binding.authorize("tool", read, {"path": "main.txt:stream"}) is False
    large = first / "large.txt"
    large.write_bytes(b"a" * (engineering_files.MAX_EDIT_BYTES + 1))
    deny_backup = binding.authorize("tool", REFS["write_text"], {"path": large.name,
        "expected_sha256": file_digest(large.read_bytes()), "content": "new"})
    assert type(deny_backup) is InteractiveHardDenial and deny_backup.reason_code == "backup_required"
    assert RUN_COMMAND_REF not in {item.descriptor_ref for item in host.engineering_tool_bundle(checked_at_unix_ms=1).descriptors}
    first.rename(tmp_path / "old-first")
    first.mkdir()
    (first / "main.txt").write_text("substitution", encoding="utf-8")
    assert binding.authorize("tool", read, {"path": "main.txt"}) is False


def test_parent_can_use_owned_child_root_but_child_cannot_read_parent_or_sibling(native, tmp_path):
    _, _, invoke, session = native
    parent = tmp_path / "parent"
    child, sibling = (parent / name for name in ("child", "sibling"))
    for path in (parent, child, sibling):
        path.mkdir()
        (path / "owned.txt").write_text(path.name, encoding="utf-8")
    parent_scope, _ = session(parent)
    _, child_binding = session(child, parent=parent_scope["project_id"])
    session(sibling, parent=parent_scope["project_id"])
    parent_binding = invoke("llm.interactive.model_options", **parent_scope)
    assert parent_binding.authorize("tool", REFS["read_text"], {"path": str(child / "owned.txt")}) is True
    assert child_binding.authorize("tool", REFS["read_text"], {"path": "owned.txt"}) is True
    for forbidden in (parent, sibling):
        assert child_binding.authorize("tool", REFS["read_text"], {"path": str(forbidden / "owned.txt")}) is False


def test_search_result_relative_names_survive_existing_model_redaction(native, tmp_path):
    host, _, _, session = native
    project = tmp_path / "project"
    project.mkdir()
    (project / "sample.txt").write_bytes(b"needle")
    _, binding = session(project)
    turn = start(binding)
    ref = REFS["search_text"]
    result = _physical(host, binding, turn, ref, {"text": "needle"})
    descriptor = next(item for item in host.engineering_tool_bundle(checked_at_unix_ms=1).descriptors
                      if item.descriptor_ref == ref)
    projected = CurrentToolProjector().project_current(descriptor=descriptor, outcome=result)
    assert projected["result"]["matches"][0]["relative_entry"] == "sample.txt"
    assert "path" not in projected["result"]["matches"][0]
    assert str(project) not in str(projected)


def test_project_hard_link_never_supplies_outside_bytes(native, tmp_path):
    _, _, _, session = native
    project = tmp_path / "project"
    project.mkdir()
    outside = tmp_path / "outside.txt"
    outside.write_bytes(b"secret outside")
    link = project / "alias.txt"
    try:
        os.link(outside, link)
    except OSError:
        pytest.skip("fixture filesystem cannot create an actual hard link")
    _, binding = session(project)
    assert binding.authorize("tool", REFS["read_text"], {"path": link.name}) is False
    assert binding.authorize("tool", REFS["write_text"], {"path": link.name, "content": "denied",
        "expected_sha256": file_digest(outside.read_bytes())}) is False
    assert outside.read_bytes() == b"secret outside"


def test_new_file_conflict_preserves_user_file_even_if_it_arrives_at_publish(file_service):
    work, files, *_ = file_service
    path = work / "new.txt"
    @contextmanager
    def user_wins():
        path.write_bytes(b"manual write")
        yield

    with pytest.raises(EngineeringUnavailable, match="revision_conflict"):
        files(path.name).edit("write_text", {"content": "agent", "expected_sha256": None}, target=None,
            native_file_id=None, commit_guard=user_wins, backup=lambda _: pytest.fail("a new file needs no backup"),
            restore=lambda _: pytest.fail("not a restoration"))
    assert path.read_bytes() == b"manual write"
    assert list(work.glob(".yichen-engineering-*.tmp")) == []


def test_only_exact_live_reference_and_no_write_or_child_implicit_attachment(native, tmp_path):
    host, gateway, invoke, session = native
    scope, binding = session(None)
    big = tmp_path / "borrowed.txt"
    with big.open("wb") as handle:
        handle.write(b"approved text\n")
        for _ in range(10):
            handle.write(b"x\n" * (512 * 1024))
    adjacent = big.with_name("other.txt")
    adjacent.write_text("not authorized", encoding="utf-8")
    gateway.selected = big
    picked = invoke("conversation.framework.attachment.select", **scope, request_id=uuid4().hex, limit=1)
    aid = invoke("conversation.framework.attachment.add", **scope, request_id=uuid4().hex,
                 selection_ref=picked["items"][0]["selection_ref"])["attachment"]["id"]
    assert binding.authorize("tool", REFS["read_text"], {"path": str(big)}) is True
    assert binding.authorize("tool", REFS["read_text"], {"path": str(adjacent)}) is False
    assert binding.authorize("tool", REFS["write_text"], {"path": str(big), "content": "no", "expected_sha256": None}) is False
    context = host._issued[binding]
    child = replace(context, child=SimpleNamespace(attachment_ids=()))
    assert host._engineering._attachment(child, big) is None
    turn = start(binding)
    args = {"path": str(big)}
    assert _physical(host, binding, turn, REFS["read_text"], args).payload["content"].startswith("approved text\n")

    def remove():
        invoke("conversation.framework.attachment.remove", **scope, request_id=uuid4().hex, attachment_id=aid)

    after_removal = _physical(host, binding, turn, REFS["read_text"], args, before=remove)
    assert after_removal.executed is False
    assert big.exists() and binding.authorize("tool", REFS["read_text"], {"path": str(big)}) is False


def _add_owned_attachment(host, gateway, invoke, scope, source):
    gateway.selected = source
    picked = invoke("conversation.framework.attachment.select", **scope, request_id=uuid4().hex, limit=1)
    attachment = invoke("conversation.framework.attachment.add", **scope, request_id=uuid4().hex,
                        selection_ref=picked["items"][0]["selection_ref"])["attachment"]
    assert attachment["kind"] == "copy"
    path = host.attachments.owner.root / "copies" / scope["conversation_id"] / attachment["id"]
    return attachment["id"], path


def test_owned_attachment_read_does_not_grant_directory_write_other_session_or_changed_bytes(native, tmp_path):
    host, gateway, invoke, session = native
    scope, binding = session(None)
    _, other_binding = session(None)
    source = tmp_path / "selected.txt"
    content = b"One owned attachment\n" * 1100
    source.write_bytes(content)
    attachment_id, path = _add_owned_attachment(host, gateway, invoke, scope, source)
    neighbor = path.with_name(uuid4().hex)
    neighbor.write_bytes(b"Private neighbor without a live attachment record")

    ref = REFS["read_text"]
    args = {"path": str(path)}
    protected = InteractiveHardDenial("protected_path")
    assert binding.authorize("tool", ref, args) is True
    assert other_binding.authorize("tool", ref, args) == protected
    assert binding.authorize("tool", ref, {"path": str(neighbor)}) == protected
    assert binding.authorize("tool", ref, {"path": str(source)}) is False
    assert binding.authorize("tool", REFS["list_directory"], {"path": str(path.parent)}) == protected
    assert binding.authorize("tool", REFS["write_text"], {**args, "content": "denied", "expected_sha256": None}) == protected
    context = host._issued[binding]
    child = replace(context, child=SimpleNamespace(attachment_ids=()))
    assert host._engineering._attachment(child, path, copied=True) is None
    disclosed = replace(child, child=SimpleNamespace(attachment_ids=(attachment_id,)))
    assert host._engineering._attachment(disclosed, path, copied=True).attachment_id == attachment_id

    turn = start(binding)
    first = _physical(host, binding, turn, ref, args).payload
    offset = first["next_offset"]
    second = _physical(host, binding, turn, ref, {**args, "offset": offset}).payload
    assert first["attachment_name"] == source.name and second["next_offset"] is None
    assert (first["content"] + second["content"]).encode("utf-8") == content

    def mutate_without_stat_change():
        info = path.stat()
        path.write_bytes(b"x" * len(content))
        os.utime(path, ns=(info.st_atime_ns, info.st_mtime_ns))

    result = _physical(host, binding, turn, ref, args, before=mutate_without_stat_change)
    assert result.executed is False and result.error.code == "conversation.framework.engineering_attachment_unavailable"
    invoke("conversation.framework.attachment.remove", **scope, request_id=uuid4().hex, attachment_id=attachment_id)
    assert binding.authorize("tool", ref, args) == protected and source.read_bytes() == content


def test_pdf_worker_result_is_dropped_if_attachment_revoked_during_extraction(native, tmp_path, monkeypatch):
    host, gateway, invoke, session = native
    scope, binding = session(None)
    source = tmp_path / "selected.pdf"
    source.write_bytes(b"%PDF synthetic worker race")
    attachment_id, path = _add_owned_attachment(host, gateway, invoke, scope, source)

    def worker(data, **_):
        assert data == source.read_bytes()
        invoke("conversation.framework.attachment.remove", **scope, request_id=uuid4().hex, attachment_id=attachment_id)
        return b"Must not be disclosed after revocation", 1

    monkeypatch.setattr(engineering, "extract_attachment_pdf", worker)
    outcome = _physical(host, binding, start(binding), REFS["read_text"], {"path": str(path)})
    assert outcome.executed is False and outcome.error.code == "conversation.framework.engineering_path_changed"
    assert source.is_file() and not path.exists()


def _physical(host, binding, turn, ref, arguments, approve=None, *, attempt=None, before=lambda: None,
              sequence_revision=0, browser_revision=None, expect_authorized=True, is_cancelled=lambda: False):
    if approve is None:
        approve = lambda: binding.authorize("tool", ref, arguments)
    backend = host.engineering_tool_bundle(checked_at_unix_ms=1).backends[ref]
    execution, attempt = uuid4().hex, attempt or uuid4().hex
    call = SimpleNamespace(descriptor_ref=ref, arguments=arguments)
    turn_view = SimpleNamespace(binding=binding, execution_id=execution, turn_id=turn["turn_id"],
                                engineering_sequence_revision=sequence_revision, browser_sequence_revision=browser_revision)
    request = SimpleNamespace(descriptor_ref=ref, arguments=arguments, execution_id=execution, source_artifacts=(),
                              request_sha256="a" * 64, attempt_ref=attempt, idempotency_key=attempt, generation=1,
                              deadline_unix_ms=time_ns() // 1_000_000 + 10_000)
    ctx = SimpleNamespace(assert_request=lambda value: None,
        execution_control=lambda: SimpleNamespace(assert_current_authority=lambda **_: None), is_cancelled=is_cancelled,
        remaining_timeout_ms=lambda: 10_000)

    def effect(_turn, _call, *, record, authorize_dispatch):
        assert authorize_dispatch() is expect_authorized
        if not expect_authorized:
            return None
        before()
        result = backend.execute(request, context=ctx)
        assert backend.execute(request, context=ctx).disposition is ToolExecutionDisposition.NOT_EXECUTED
        return result

    return run_engineering_effect(effect, turn_view, call, record=None, authorize_dispatch=approve)


def test_old_engineering_disclosure_does_not_reopen_after_sequence_reenable(native, tmp_path):
    host, gateway, _, session = native
    root = tmp_path / 'project'
    root.mkdir()
    (root / 'note.txt').write_text('unchanged', encoding='utf-8')
    _, binding = session(root)
    turn = start(binding)
    args = {'path': 'note.txt'}
    assert _physical(host, binding, turn, REFS['read_text'], args).payload['content'] == 'unchanged'
    gateway.sequence_revision = None
    assert _physical(host, binding, turn, REFS['read_text'], args).executed is False
    gateway.sequence_revision = 2
    assert _physical(host, binding, turn, REFS['read_text'], args).executed is False
    assert (root / 'note.txt').read_text(encoding='utf-8') == 'unchanged'
    assert [fact['phase'] for fact in gateway.sequence_facts] == ['start', 'terminal']
    assert gateway.sequence_facts[-1]['outcome'] == 'succeeded'
    assert gateway.sequence_facts[-1]['elapsed_ms'] >= 0
    assert 'note.txt' not in str(gateway.sequence_facts) and 'unchanged' not in str(gateway.sequence_facts)


def _approve(invoke, scope, auth):
    events = invoke("llm.interactive.events.read", **scope)["events"]
    event = next(event["payload"] for event in reversed(events) if event["kind"] == "approval.requested")
    invoke("conversation.framework.approval.resolve", **scope, decision="approve",
           **{key: event[key] for key in ("approval_id", "action_sha256", "permission_revision")})
    assert auth.decision.result(timeout=1) is True


_READY_PAGE = {"lease": {"lease_ref": "lease-example", "generation": 2},
               "page": {"page_ref": "page-example", "generation": 3}, "document_generation": 4}


def test_browser_page_offer_uses_pathless_current_native_scope_and_one_dispatch(native, monkeypatch):
    host, gateway, _, session = native
    gateway.extra_tool_refs = (BROWSER_OBSERVE_REF,)
    monkeypatch.setattr(host, "_create_internal_directory", None)
    _, binding = session(None)
    turn = start(binding)
    assert host._issued[binding].scope.directory_grant_ref is None
    monkeypatch.setattr(host._engineering, "_projects", lambda *_, **__: pytest.fail("page offer resolved a filesystem grant"))
    ref = BROWSER_PAGE_OFFER_REF
    for forbidden in ({"url": "https://example.com"}, {"path": "preview.html"}, {"owner_epoch": 1},
                      {"lease": {**_READY_PAGE["lease"], "owner": "forged"}}, {"document_generation": 4.0}):
        assert binding.authorize("tool", ref, {**_READY_PAGE, **forbidden}) is False
    receipt = {"offer_ref": uuid4().hex, "origin": "https://example.com"}
    gateway.browser_offer = lambda _: receipt
    now = time_ns() // 1_000_000
    result = _physical(host, binding, turn, ref, _READY_PAGE, browser_revision=0)
    assert result.disposition is ToolExecutionDisposition.EXECUTED_WITH_EFFECT
    assert result.payload == receipt
    calls = [value for action, value in gateway.requests if action == "browser.page.offer"]
    assert len(calls) == 1
    wire = calls[0]
    assert wire["scope"] == {key: host.native_browser_scope(binding)[key]
                             for key in ("project_id", "conversation_id", "owner_epoch")}
    assert {key: wire[key] for key in _READY_PAGE} == _READY_PAGE
    assert wire.keys() == _READY_PAGE.keys() | {"scope", "operation_id", "deadline_unix_ms", "sequence_revision"}
    assert wire["sequence_revision"] == 0 and len(wire["operation_id"]) == 32
    assert now < wire["deadline_unix_ms"] <= time_ns() // 1_000_000 + 6_000
    assert not any(action.startswith("browser.document.") for action, _ in gateway.requests)


def test_browser_page_offer_requires_borrowed_browser_capability_and_both_live_revisions(native):
    host, gateway, invoke, session = native
    ref = BROWSER_PAGE_OFFER_REF
    _, missing_browser = session(None)
    assert ref not in missing_browser.tool_refs
    gateway.extra_tool_refs = (BROWSER_OBSERVE_REF,)
    scope, binding = session(None)
    turn = start(binding)
    delegated = invoke("llm.interactive.model_options", **scope, _effect_current=lambda: True)
    assert ref not in delegated.tool_refs
    for browser_revision in (None, 1):
        assert _physical(host, binding, turn, ref, _READY_PAGE, browser_revision=browser_revision,
                         expect_authorized=False) is None
    assert not any(action == "browser.page.offer" for action, _ in gateway.requests)

    def revoke_sequence():
        gateway.sequence_revision = 2

    stale = _physical(host, binding, turn, ref, _READY_PAGE, browser_revision=0, before=revoke_sequence)
    assert stale.disposition is ToolExecutionDisposition.NOT_EXECUTED
    gateway.sequence_revision = 0

    def revoke_observe():
        gateway.extra_tool_refs = ()

    revoked = _physical(host, binding, turn, ref, _READY_PAGE, browser_revision=0, before=revoke_observe)
    assert revoked.disposition is ToolExecutionDisposition.NOT_EXECUTED
    assert not any(action == "browser.page.offer" for action, _ in gateway.requests)


def test_browser_page_offer_keeps_original_approval_expiry_and_reports_unknown_without_resending(native, monkeypatch):
    host, gateway, invoke, session = native
    gateway.extra_tool_refs = (BROWSER_OBSERVE_REF,)
    scope, binding = session(None, mode="user_approval")
    turn = start(binding)
    ref = BROWSER_PAGE_OFFER_REF
    approval = binding.authorize("tool", ref, _READY_PAGE)
    assert type(approval) is InteractiveApprovalRequired
    _approve(invoke, scope, approval)

    def expire_after_consume():
        from core.conversation_framework import engineering_tools

        elapsed = monotonic() + 3600
        patch.setattr(engineering_tools, "monotonic", lambda: elapsed)

    with monkeypatch.context() as patch:
        expired = _physical(host, binding, turn, ref, _READY_PAGE, approve=approval.consume,
                            browser_revision=0, before=expire_after_consume)
    assert expired.payload == {"failure_code": "conversation.framework.approval_expired"}
    assert not any(action == "browser.page.offer" for action, _ in gateway.requests)

    def lose_receipt(_):
        raise SidecarHostGatewayError("sidecar.host_request_timed_out")

    gateway.browser_offer = lose_receipt
    approval = binding.authorize("tool", ref, _READY_PAGE)
    _approve(invoke, scope, approval)
    with pytest.raises(FrameworkError, match="engineering_browser_offer_unconfirmed"):
        _physical(host, binding, turn, ref, _READY_PAGE, approve=approval.consume, browser_revision=0)
    assert len([action for action, _ in gateway.requests if action == "browser.page.offer"]) == 1


def test_risk_config_and_approval_leave_native_file_grants_independent(native, tmp_path):
    host, gateway, invoke, session = native
    project, outside = tmp_path / "project", tmp_path / "outside"
    project.mkdir()
    outside.mkdir()
    target = project / "current.txt"
    target.write_bytes(b"original")
    foreign = outside / "private.txt"
    foreign.write_bytes(b"must not discover")
    archive = project / "material.zip"
    with zipfile.ZipFile(archive, "w") as output:
        output.writestr("note.txt", "archive note")
        output.writestr("example/.env", "fixture material")
    scope, binding = session(project, mode="auto_review")
    turn = start(binding)

    def set_risk(expected_revision, **risk):
        return invoke("conversation.framework.permissions.set", kind="defaults", expected_revision=expected_revision,
            default_mode="auto_review", custom_rules={}, review_risk_rules={
                "low": "allow", "medium": "auto_review", "high": "auto_review", "unknown": "user_approval", **risk})

    assert binding.authorize("tool", REFS["list_directory"], {"path": "."}) is True
    assert binding.authorize("tool", REFS["list_directory"], {"path": str(outside)}) is False
    for action, args in (("read_text", {"path": target.name}), ("list_zip", {"path": archive.name}),
                         ("read_zip_text", {"path": archive.name, "member": "note.txt"})):
        assert binding.authorize("tool", REFS[action], args) is True
        assert _physical(host, binding, turn, REFS[action], args).state is ToolAttemptState.SUCCEEDED
    search = binding.authorize("tool", REFS["search_text"], {"text": "original"})
    restricted = binding.authorize("tool", REFS["read_zip_text"], {"path": archive.name, "member": "example/.env"})
    assert all(type(action) is InteractiveApprovalRequired and not action.decision.done() for action in (search, restricted))
    write = {"path": target.name, "expected_sha256": file_digest(target.read_bytes()), "content": "changed"}
    approval = binding.authorize("tool", REFS["write_text"], write)
    assert type(approval) is InteractiveApprovalRequired
    events = invoke("llm.interactive.events.read", **scope)["events"]
    search_event, archive_event, event = [item["payload"] for item in events if item["kind"] == "approval.requested"]
    assert search_event["preview"]["review_risk"] == {"level": "medium", "reason": "project_content_scan"}
    assert archive_event["preview"]["review_risk"] == {"level": "medium", "reason": "sensitive_named_material_read"}
    assert archive_event["preview"]["member"] == "example/.env"
    assert event["preview"]["review_risk"] == {"level": "medium", "reason": "overwrites_existing_file"}
    assert event["preview"]["overwrite_safety_copy"] == "required_and_verified_by_owner_before_write"
    assert "restore_copy" not in event["preview"]
    _approve(invoke, scope, approval)
    assert set_risk(0, medium="allow")["revision"] == 1
    assert not approval.consume() and all(pending.decision.result(timeout=1) is False for pending in (search, restricted))
    assert host.validate_binding(binding) and target.read_bytes() == b"original"
    assert binding.authorize("tool", REFS["write_text"], {**write, "path": str(foreign)}) is False
    assert binding.authorize("tool", REFS["write_text"], write) is True
    with pytest.raises(FrameworkError, match="permission_request_invalid"):
        set_risk(1, unknown="allow")

    # Tighten after the original automatic gateway decision, before backend IO.
    result = _physical(host, binding, turn, REFS["write_text"], write,
                       before=lambda: set_risk(1, medium="user_approval"))
    assert result.disposition is ToolExecutionDisposition.NOT_EXECUTED
    assert target.read_bytes() == b"original"
    listed = _physical(host, binding, turn, REFS["list_directory"], {})
    assert listed.state is ToolAttemptState.SUCCEEDED
    assert foreign.read_bytes() == b"must not discover"
    assert all(action != "directory.access.select" for action, _ in gateway.requests)


@pytest.mark.parametrize(("mode", "write_mode"), [
    ("full", "allow"), ("auto_review", "auto_review"), ("user_approval", "user_approval"), ("custom", "user_approval"),
])
def test_scoped_reads_and_recoverable_edits_across_permission_modes(native, tmp_path, mode, write_mode):
    host, _, invoke, session = native
    project = tmp_path / "project"
    project.mkdir()
    target = project / "note.txt"
    target.write_bytes(b"before")
    scope, binding = session(project, mode=mode)
    turn = start(binding)
    reviews = []

    def review(_model, request):
        reviews.append(request)
        result = Future()
        result.set_result(True)
        return result

    host._approval_model_ref = lambda *_: "configured-reviewer"
    host._review_action = review
    read = _physical(host, binding, turn, REFS["read_text"], {"path": target.name})
    assert read.state is ToolAttemptState.SUCCEEDED and read.payload["content"] == "before"
    arguments = {"path": target.name, "expected_sha256": read.payload["sha256"], "content": "after"}
    if write_mode == "allow":
        write = _physical(host, binding, turn, REFS["write_text"], arguments)
    else:
        approval = binding.authorize("tool", REFS["write_text"], arguments)
        assert type(approval) is InteractiveApprovalRequired
        events = invoke("llm.interactive.events.read", **scope)["events"]
        [request] = [item["payload"] for item in events if item["kind"] == "approval.requested"]
        assert request["mode"] == write_mode and target.read_bytes() == b"before"
        if write_mode == "auto_review":
            assert approval.decision.result(timeout=2) is True
        else:
            assert not approval.decision.done()
            _approve(invoke, scope, approval)
        write = _physical(host, binding, turn, REFS["write_text"], arguments, approval.consume)
    assert write.state is ToolAttemptState.SUCCEEDED and target.read_bytes() == b"after"
    assert len(reviews) == int(write_mode == "auto_review")
    backups = _physical(host, binding, turn, REFS["list_backups"], {"path": target.name})
    assert backups.state is ToolAttemptState.SUCCEEDED
    assert backups.payload["backups"][0]["original_sha256"] == file_digest(b"before")


@pytest.mark.parametrize("decision", ["deny", "user_approval"])
def test_custom_can_still_deny_or_ask_for_scoped_reads(native, tmp_path, decision):
    _, _, invoke, session = native
    project = tmp_path / "project"
    project.mkdir()
    (project / "note.txt").write_bytes(b"fixture")
    scope, _ = session(project, mode="custom")
    invoke("conversation.framework.permissions.set", kind="defaults", expected_revision=0,
           default_mode="custom", custom_rules={REFS["read_text"]: decision})
    binding = invoke("llm.interactive.model_options", **scope)
    start(binding)
    policy = binding.authorize("tool", REFS["read_text"], {"path": "note.txt"})
    if decision == "deny":
        assert policy is False
    else:
        assert type(policy) is InteractiveApprovalRequired and not policy.decision.done()


def test_approved_overwrite_cannot_write_after_exact_directory_revocation(native, tmp_path):
    host, gateway, invoke, session = native
    scope, binding = session(None, mode="auto_review")
    directory = tmp_path / "outside"
    directory.mkdir()
    file = directory / "sample.txt"
    file.write_bytes(b"before")
    turn = start(binding)
    gateway.selected = directory
    args = {"path": str(directory), "access": "write", "reason": "fixture scope"}
    auth = binding.authorize("tool", REFS["request_directory"], args)
    _approve(invoke, scope, auth)
    granted = _physical(host, binding, turn, REFS["request_directory"], args, auth.consume)
    assert granted.payload["status"] == "granted"
    write = {"path": str(file), "expected_sha256": file_digest(file.read_bytes()), "content": "after"}
    approval = binding.authorize("tool", REFS["write_text"], write)
    _approve(invoke, scope, approval)
    values = invoke(LIST_ADDITIONAL_DIRECTORIES, **scope)
    def revoke():
        invoke(REVOKE_ADDITIONAL_DIRECTORY, **scope, expected_revision=values["revision"],
               grant_ref=granted.payload["grant_ref"])
    result = _physical(host, binding, turn, REFS["write_text"], write, approval.consume, before=revoke)
    assert result.disposition is ToolExecutionDisposition.NOT_EXECUTED
    assert file.read_bytes() == b"before"


def test_native_exact_directory_request_approval_picker_read_only_and_revocation(native, tmp_path):
    host, gateway, invoke, session = native
    scope, binding = session(None)
    outside = tmp_path / "outside"
    outside.mkdir()
    source = outside / "readable.txt"
    source.write_bytes(b"visible only after human grants it")
    turn = start(binding)
    args = {"path": str(outside), "access": "read", "reason": "inspect the referenced project notes"}
    assert binding.authorize("tool", REFS["read_text"], {"path": str(source)}) is False
    auth = binding.authorize("tool", REFS["request_directory"], args)
    assert isinstance(auth, InteractiveApprovalRequired) and not auth.decision.done()
    assert not gateway.requests
    _approve(invoke, scope, auth)
    gateway.selected = outside
    result = _physical(host, binding, turn, REFS["request_directory"], args, auth.consume)
    assert result.payload["status"] == "granted"
    assert [action for action, _ in gateway.requests] == ["directory.access.select"]
    read_args = {"path": str(source)}
    read = _physical(host, binding, turn, REFS["read_text"], read_args)
    assert read.payload["content"] == "visible only after human grants it"
    assert binding.authorize("tool", REFS["request_directory"], args) is False
    assert binding.authorize("tool", REFS["write_text"], {**read_args,
        "expected_sha256": read.payload["sha256"], "content": "read-only"}) is False
    grants = invoke(LIST_ADDITIONAL_DIRECTORIES, **scope)

    def revoke():
        invoke(REVOKE_ADDITIONAL_DIRECTORY, **scope, grant_ref=result.payload["grant_ref"], expected_revision=grants["revision"])

    late = _physical(host, binding, turn, REFS["read_text"], read_args, before=revoke)
    assert late.executed is False and late.payload["failure_code"].endswith("engineering_denied")
    assert binding.authorize("tool", REFS["read_text"], read_args) is False and source.is_file()


def test_approved_file_identity_replacement_cannot_write(native, tmp_path):
    host, _, invoke, session = native
    root = tmp_path / "project"
    root.mkdir()
    path = root / "example.txt"
    path.write_bytes(b"original")
    scope, binding = session(root, "user_approval")
    start(binding)
    args = {"path": path.name, "expected_sha256": file_digest(b"original"), "content": "proposed"}
    auth = binding.authorize("tool", REFS["write_text"], args)
    assert isinstance(auth, InteractiveApprovalRequired)
    _approve(invoke, scope, auth)
    path.rename(root / "previous.txt")
    path.write_bytes(b"original")
    assert auth.consume() is False and path.read_bytes() == b"original"
    assert not (host._engineering.backups.root / binding.conversation_id).exists()


def test_unknown_after_partial_write_and_failed_restore_exposes_verified_backup(native, tmp_path, monkeypatch):
    host, _, _, session = native
    root = tmp_path / "work"
    root.mkdir()
    path = root / "file.txt"
    path.write_bytes(b"original")
    _, binding = session(root)
    turn = start(binding)

    def broken(handle, data):
        if data == b"new contents":
            handle.seek(0)
            handle.write(b"partial")
        raise OSError("fixture: both write and same-handle restore failed")

    monkeypatch.setattr(engineering_files, "_write_bytes", broken)
    result = _physical(host, binding, turn, REFS["write_text"], {"path": path.name,
                       "expected_sha256": file_digest(b"original"), "content": "new contents"})
    assert result.state is ToolAttemptState.OUTCOME_UNKNOWN and result.executed is None and result.effect is None
    assert result.retryable is False and result.payload["status"] == "write_outcome_unknown"
    assert host._engineering.backups.load(binding.conversation_id, binding.project_id, path,
                                         result.payload["backup_ref"]) == b"original"
    assert path.read_bytes() != b"original"
    discovered = _physical(host, binding, turn, REFS["list_backups"], {"path": path.name})
    row = discovered.payload["backups"][0]
    assert row["backup_ref"] == result.payload["backup_ref"]
    assert row["original_sha256"] == file_digest(b"original") and row["saved_at_unix_ms"] > 0
    assert set(row) == {"backup_ref", "original_sha256", "saved_at_unix_ms"}


def test_child_needs_explicit_tool_and_cannot_request_extra_directories(native, tmp_path):
    host, _, _, session = native
    root = tmp_path / "work"
    root.mkdir()
    (root / "main.txt").write_bytes(b"child delegated bytes")
    outside = tmp_path / "extra"
    outside.mkdir()
    _, binding = session(root)
    turn = start(binding)
    admitted = []

    def launch(child, request):
        receipt = {"request_id": request.request_id, "request_sha256": "a" * 64, "turn_id": uuid4().hex,
                   "turn_epoch": uuid4().hex, "action": "start", "disposition": "accepted", "model_option_ref": MODEL,
                   "text": request.text}
        child.append_event(uuid4().hex, "turn.command", receipt)
        child.transition(receipt["turn_id"], "queued")
        child.append_event(uuid4().hex, "turn.state", {"turn_id": receipt["turn_id"], "turn_epoch": receipt["turn_epoch"], "state": "queued"})
        admitted.append((child, receipt))
        return receipt

    def spawn(**options):
        return host.execute_agent_effect(binding, turn["turn_id"], uuid4().hex,
            {"action": "spawn", "text": "bounded engineering task", **options}, launch=launch)

    spawn()
    spawn(tool_refs=[REFS["read_text"], REFS["request_directory"]])
    implicit, _ = admitted[0]
    explicit, child_turn = admitted[1]
    read_args = {"path": "main.txt"}
    assert implicit.authorize("tool", REFS["read_text"], read_args) is False
    assert explicit.authorize("tool", REFS["read_text"], read_args) is True
    assert explicit.authorize("tool", REFS["request_directory"], {"path": str(outside), "access": "read", "reason": "no"}) is False
    result = _physical(host, explicit, child_turn, REFS["read_text"], read_args)
    assert result.payload["content"] == "child delegated bytes"


@pytest.fixture
def command_slot(tmp_path):
    slot = tmp_path / "resources" / "yichen-command-sandbox-elevated"
    slot.mkdir(parents=True)
    content = b"non-executable fixture for the pinned CLI transport"
    (slot / HELPER_NAME).write_bytes(content)
    manifest = {"protocol": PROTOCOL, "helper_version": HELPER_VERSION, "executable": HELPER_NAME,
                "sha256": file_digest(content), "codex_commit": CODEX_COMMIT}
    (slot / "manifest.json").write_bytes(canonical(manifest))
    return slot, manifest


def test_helper_catalog_requires_exact_elevated_protocol_revision_and_name(command_slot):
    slot, manifest = command_slot
    assert _load_installation(slot).sha256 == manifest["sha256"]
    for change in ({"protocol": "yichen.windows-command-sandbox.v1"},
                   {"executable": "yichen-command-sandbox.exe"},
                   {"codex_commit": "6cd3d58f05d3447e67109cfb75e042803b843ca4"},
                   {"codex_commit": "b" * 40}, {"available": True}):
        (slot / "manifest.json").write_bytes(canonical(manifest | change))
        with pytest.raises(EngineeringUnavailable, match="sandbox_unavailable"):
            _load_installation(slot)


@pytest.mark.skipif(os.name != "nt", reason="Windows packaging contract")
def test_command_status_ignores_source_legacy_slot_and_unreviewed_candidate(command_slot, monkeypatch):
    slot, manifest = command_slot
    old = slot.parent / "yichen-command-sandbox"
    old.mkdir()
    (old / "manifest.json").write_bytes(b"{}")
    (slot / "qualification.json").write_bytes(canonical({"sha256": manifest["sha256"], "ready": True}))
    monkeypatch.setattr(engineering_commands, "_system_directory", lambda: pytest.fail("unreviewed helper reached CLI"))
    monkeypatch.setattr(engineering_commands.sys, "frozen", False, raising=False)
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=None)["reason"] == "command_helper_not_packaged"
    monkeypatch.setattr(engineering_commands.sys, "frozen", True, raising=False)
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=None)["reason"] == "command_helper_unverified"
    slot.rename(slot.with_name("not-a-product-slot"))
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=None)["reason"] == "command_helper_not_packaged"
    assert SandboxedCommands.discover(resource_root=slot.parent, protected_roots=()) is None


@pytest.mark.skipif(os.name != "nt", reason="exercises the Windows executable pin with a fake runner")
def test_command_status_pins_reviewed_bytes_and_projects_only_fixed_reasons(command_slot, monkeypatch):
    slot, manifest = command_slot
    system = slot.parent / "System32"
    monkeypatch.setattr(engineering_commands.sys, "frozen", True, raising=False)
    monkeypatch.setattr(engineering_commands, "_DIAGNOSTIC_HELPERS", frozenset({manifest["sha256"]}))
    monkeypatch.setattr(engineering_commands, "_system_directory", lambda: system)
    response = {"protocol": PROTOCOL, "state": "not_installed", "reason": "no_machine_installation",
                "codex_commit": CODEX_COMMIT}
    calls = []

    def run(_runner, argv, **options):
        assert argv == [str(slot / HELPER_NAME), "status"]
        assert options["cwd"] == slot and options["timeout_seconds"] == 3 and options["output_limit_bytes"] == 4096
        assert options["input_bytes"] == b"" and options["environment_mode"] == "replace"
        assert options["environment"] == {"SystemRoot": str(system.parent), "WINDIR": str(system.parent)}
        calls.append(argv)
        return SimpleNamespace(exit_code=0, stdout=canonical(response).decode(), stderr="")

    monkeypatch.setattr(engineering_commands.ControlledProcessRunner, "run", run)
    read = lambda: SandboxedCommands.installed_status(resource_root=slot.parent, active=None)
    assert read() == response
    response.update(state="available", reason="machine_installation_ready")
    assert read() == response | {"state": "repair_required", "reason": "machine_installation_not_qualified"}
    assert SandboxedCommands.discover(resource_root=slot.parent, protected_roots=()) is None
    response.update(state="repair_required", reason="private path or uncontrolled helper message")
    assert read() == response | {"state": "failed", "reason": "command_status_unavailable"}
    (slot / HELPER_NAME).write_bytes(b"swapped bytes under the same manifest")
    assert read()["reason"] == "command_status_unavailable"
    assert len(calls) == 3


@pytest.mark.skipif(os.name != "nt", reason="exercises synthetic Windows runtime admission")
def test_command_status_uses_fresh_probe_and_matching_runtime_epochs(command_slot, monkeypatch):
    slot, manifest = command_slot
    monkeypatch.setattr(engineering_commands.sys, "frozen", True, raising=False)
    monkeypatch.setattr(engineering_commands, "_DIAGNOSTIC_HELPERS", frozenset({manifest["sha256"]}))
    monkeypatch.setattr(engineering_commands, "_REVIEWED_RUNTIME_HELPERS", frozenset({(CODEX_COMMIT, manifest["sha256"])}))
    monkeypatch.setattr(engineering_commands, "_system_directory", lambda: slot.parent / "System32")
    ready = {"protocol": PROTOCOL, "state": "available", "reason": "machine_installation_ready", "codex_commit": CODEX_COMMIT}
    probe = {"protocol": PROTOCOL, "helper_version": HELPER_VERSION, "status": "ready",
             "evidence": {**engineering_commands.EVIDENCE, "phase": "capability_probe"},
             "install_epoch": "a" * 64, "policy_sha256": "b" * 64}
    actions = []

    def run(_runner, argv, **_):
        assert argv[0] == str(slot / HELPER_NAME) and argv[1] in {"status", "probe"}
        actions.append(argv[1])
        return SimpleNamespace(exit_code=0, stdout=canonical(ready if argv[1] == "status" else probe).decode(), stderr="")

    monkeypatch.setattr(engineering_commands.ControlledProcessRunner, "run", run)
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=None)["reason"] == "command_runtime_restart_required"
    active = SandboxedCommands.discover(resource_root=slot.parent, protected_roots=())
    assert active is not None
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=active) == ready
    probe["policy_sha256"] = "c" * 64
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=active)["reason"] == "command_runtime_restart_required"
    probe["evidence"]["deny_protected_objects"] = False
    assert SandboxedCommands.installed_status(resource_root=slot.parent, active=active)["reason"] == "command_status_unavailable"
    assert actions == ["status", "probe", "status", "probe", "status", "probe", "status", "probe"]


@pytest.mark.parametrize("operation", [ENGINEERING_COMMAND_STATUS, PLUGIN_REPOSITORY_RECEIPT])
def test_native_command_status_and_private_receipt_do_not_recover_cleanup(native, monkeypatch, operation):
    host, gateway, invoke, _ = native
    monkeypatch.setattr(host, "recover_cleanup", lambda: pytest.fail("cold read resumed a cleanup"))
    assert operation in NATIVE_OPERATIONS and operation not in FRAMEWORK_OPERATIONS
    if operation == PLUGIN_REPOSITORY_RECEIPT:
        assert invoke(operation, delivery_id=uuid4().hex) == {"receipt": None}
    else:
        monkeypatch.setattr(engineering_commands.sys, "frozen", False, raising=False)
        with pytest.raises(FrameworkError, match="engineering_command_status_denied"):
            host.dispatch(operation, {})
        with pytest.raises(FrameworkError, match="engineering_command_status_request_invalid"):
            invoke(operation, action="apply")
        state, reason = (("not_installed", "command_helper_not_packaged") if os.name == "nt"
                         else ("failed", "unsupported_platform"))
        assert invoke(operation) == {"protocol": PROTOCOL, "state": state, "reason": reason, "codex_commit": CODEX_COMMIT}
        assert RUN_COMMAND_REF not in {item.descriptor_ref for item in host.engineering_tool_bundle(checked_at_unix_ms=1).descriptors}
    assert gateway.requests == [] and not host._native_cleanup_scanned


def test_cold_unknown_reopens_turn_and_original_remains_exportable_from_native_owner(tmp_path):
    data, resources, project_root = (tmp_path / item for item in ("data", "resources", "project"))
    for root in (data, resources, project_root):
        root.mkdir()
    gateway = _Gateway()
    roots = SimpleNamespace(data_root=data, resource_root=resources)
    host = None

    def reopen():
        return NativeConversationHost(roots=roots, model_options=lambda: (MODEL,), tool_options=lambda: (),
                                      gateway=gateway, enable_plugin_mcp=False)

    def invoke(operation, **payload):
        with host.invocation({"owner_person_id": "person", "subject_id": "owner", "workspace_id": "workspace",
                              "identity_epoch": "epoch", "operation": operation, "payload": payload}):
            if operation == "llm.interactive.model_options":
                return host.issue_binding(**payload)
            return host.dispatch(operation, payload)

    try:
        host = reopen()
        gateway.selected = project_root
        choice = invoke("conversation.framework.project.directory.select", request_id=uuid4().hex)
        project = invoke("conversation.framework.project.create", mutation_id=uuid4().hex, title="Source",
                         directory_selection_ref=choice["directory_selection_ref"])["project"]

        def session(title):
            row = invoke("conversation.framework.session.create", mutation_id=uuid4().hex,
                         project_id=project["project_id"], title=title)["session"]
            return {"project_id": project["project_id"], "conversation_id": row["session"]["conversation_id"]}

        scope, other = session("Original"), session("Unrelated")
        binding = invoke("llm.interactive.model_options", **scope)
        turn = start(binding)
        attempt = uuid4().hex
        binding.append_event(uuid4().hex, "effect.state", {"turn_id": turn["turn_id"], "turn_epoch": turn["turn_epoch"],
                                                            "effect_id": attempt, "state": "dispatching"})
        original = b"exact recovered text\r\n"
        target = project_root / "notes.txt"
        target.write_bytes(b"uncertain contents")
        ref = host._engineering.backups.save(binding.conversation_id, binding.project_id, target, attempt, original)
        host.close()
        host = reopen()
        binding = invoke("llm.interactive.model_options", **scope)
        assert binding.authorize("start", None, None) is True
        page = invoke(LIST_BACKUPS, **scope)
        assert page["next_before"] is None and len(page["backups"]) == 1
        item = page["backups"][0]
        assert item["backup_ref"] == ref and item["relative_file"] == "notes.txt" and item["size_bytes"] == len(original)
        assert str(project_root) not in str(page) and str(original) not in str(page)
        assert invoke(LIST_BACKUPS, **other)["backups"] == []
        with pytest.raises(FrameworkError, match="backup_request_invalid"):
            invoke(EXPORT_BACKUP, **scope, backup_ref=ref, request_id=uuid4().hex, path=str(target))
        with pytest.raises(FrameworkError, match="backup_unavailable"):
            invoke(EXPORT_BACKUP, **other, backup_ref=ref, request_id=uuid4().hex)
        request = {**scope, "backup_ref": ref, "request_id": uuid4().hex}
        exported = invoke(EXPORT_BACKUP, **request)
        assert exported == {"status": "saved", "display_name": "copy.txt", "size_bytes": len(original),
                            "request_id": request["request_id"]}
        assert invoke(EXPORT_BACKUP, **request) == exported and gateway.saved == [original]
        gateway.save_status = "unknown"
        request["request_id"] = uuid4().hex
        for _ in range(2):
            with pytest.raises(FrameworkError, match="backup_export_unknown"):
                invoke(EXPORT_BACKUP, **request)
        assert [action for action, _ in gateway.requests].count("engineering.backup.save") == 2
        assert target.read_bytes() == b"uncertain contents"
        assert binding.authorize("start", None, None) is True
    finally:
        if host is not None:
            host.close()
