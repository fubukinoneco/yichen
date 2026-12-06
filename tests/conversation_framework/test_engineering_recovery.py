from __future__ import annotations

import json
import os
from uuid import uuid4

import pytest

from core.conversation_framework import FrameworkError
from core.conversation_framework.engineering_files import EngineeringBackups, _backup_receipt_target, file_digest
from core.conversation_framework.engineering_recovery import EXPORT_BACKUP, LIST_BACKUPS
from core.conversation_framework.engineering_tools import EngineeringUnavailable
from core.conversation_framework.storage import canonical, digest
from core.yichen_llm_workbench.v2.agent_runtime.contracts import InteractiveHardDenial
from core.yichen_llm_workbench.v2.contracts import ToolAttemptState
from tests.yichen_llm_workbench.test_conversation_engineering import REFS, _physical, _verbatim, native, start


@pytest.mark.skipif(os.name != "nt", reason="Windows native verbatim project grant")
def test_verbatim_grant_lists_loads_exports_and_restores_original(native, tmp_path):
    host, gateway, invoke, session = native
    project, outside = tmp_path / "project", tmp_path / "project-sibling"
    project.mkdir()
    outside.mkdir()
    path, separate = project / "notes.txt", outside / "notes.txt"
    original, older, foreign = b"original\r\n", b"older revision\n", b"ungranted bytes\n"
    path.write_bytes(original)
    separate.write_bytes(foreign)
    granted = _verbatim(project)
    scope, binding = session(granted)
    turn = start(binding)
    history_id, project_id = binding.conversation_id, binding.project_id
    effect_id = uuid4().hex
    edit = _physical(host, binding, turn, REFS["write_text"],
                     {"path": path.name, "content": "changed\n", "expected_sha256": file_digest(original)},
                     attempt=effect_id)
    assert edit.state is ToolAttemptState.SUCCEEDED and path.read_bytes() == b"changed\n"
    ref = edit.payload["backup_ref"]
    written_target = str(granted / path.name)
    assert ref == digest([project_id, history_id, written_target, effect_id, file_digest(original)])
    backups = EngineeringBackups(host._engineering.backups.root)
    receipt = backups.root / history_id / (ref + ".json")
    stored = json.loads(receipt.read_bytes())
    assert stored["target"] == written_target
    assert backups.load(history_id, project_id, path, ref) == original

    # Existing receipts can also bear the ordinary drive spelling.
    older_ref = backups.save(history_id, project_id, path, uuid4().hex, older)
    foreign_ref = backups.save(history_id, project_id, _verbatim(separate), uuid4().hex, foreign)
    rows = _physical(host, binding, turn, REFS["list_backups"], {"path": path.name}).payload["backups"]
    assert {row["backup_ref"] for row in rows} == {ref, older_ref}
    rows = invoke(LIST_BACKUPS, **scope)["backups"]
    assert {row["backup_ref"] for row in rows} == {ref, older_ref}
    assert {row["relative_file"] for row in rows} == {path.name}
    assert binding.authorize("tool", REFS["list_backups"], {"path": written_target}) is False
    exported = invoke(EXPORT_BACKUP, **scope, backup_ref=ref, request_id=uuid4().hex)
    assert exported["status"] == "saved" and gateway.saved == [original]
    with pytest.raises(FrameworkError, match="engineering_backup_denied"):
        invoke(EXPORT_BACKUP, **scope, backup_ref=foreign_ref, request_id=uuid4().hex)

    restore = REFS["restore_backup"]
    args = {"path": path.name, "expected_sha256": edit.payload["sha256"], "backup_ref": foreign_ref}
    denied = binding.authorize("tool", restore, args)
    assert type(denied) is InteractiveHardDenial and denied.reason_code == "backup_required"
    result = _physical(host, binding, turn, restore, {**args, "backup_ref": older_ref})
    assert result.state is ToolAttemptState.SUCCEEDED and path.read_bytes() == older
    result = _physical(host, binding, turn, restore,
                       {**args, "backup_ref": ref, "expected_sha256": result.payload["sha256"]})
    assert result.state is ToolAttemptState.SUCCEEDED and path.read_bytes() == original
    assert backups.load(history_id, project_id, path, result.payload["backup_ref"]) == older

    # Same native file, different stored text: the original reference must fail.
    receipt.write_bytes(canonical({**stored, "target": str(path)}))
    with pytest.raises(EngineeringUnavailable, match="engineering_backup_unavailable"):
        backups.load(history_id, project_id, path, ref)
    assert ref not in {row["backup_ref"] for row in invoke(LIST_BACKUPS, **scope)["backups"]}
    with pytest.raises(FrameworkError, match="engineering_backup_unavailable"):
        invoke(EXPORT_BACKUP, **scope, backup_ref=ref, request_id=uuid4().hex)
    assert gateway.saved == [original] and separate.read_bytes() == foreign


@pytest.mark.skipif(os.name != "nt", reason="Windows receipt path syntax")
@pytest.mark.parametrize("spelling", [
    "C:notes.txt",
    "C:/project/notes.txt",
    r"\\?\C:\project\.\notes.txt",
    r"\\?\C:\project\\notes.txt",
    r"\\?\C:\project\..\notes.txt",
    r"\\?\C:\project\notes.txt:stream",
    r"\\?\UNC\host\share\notes.txt",
    r"\\.\C:\project\notes.txt",
])
def test_backup_receipt_requires_canonical_local_absolute_target(spelling):
    with pytest.raises(EngineeringUnavailable, match="engineering_(backup_unavailable|path_unsafe)"):
        _backup_receipt_target(spelling)
