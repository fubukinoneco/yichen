"""W23T03 source-to-source upgrade witnesses; never open an installed user root."""

from base64 import b64decode
from contextlib import closing, contextmanager, nullcontext
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import sys
from time import time_ns
from types import SimpleNamespace
from uuid import uuid4
from zipfile import ZipFile

import pytest


REPO = Path(__file__).resolve().parents[2]
W23T03_EXPORT = REPO / ".validation/w23t03/public-source-final"
W23T03_RECEIPT = "8593555366216d9fab9af4c6362d5816c4bfd5eca25cba0f5e5cc43a986cbc5d"
W23T03 = W23T03_EXPORT / "tree"
PREFIX = "conversation.framework."
SCOPE = dict(owner_person_id="fixture-person", subject_id="fixture-subject", workspace_id="fixture-workspace")
ORIGINAL = {"summary": "Original project index", "navigation": "Read the original README.md."}
NEW_TEXT = "Continue inspecting the same synthetic session."


@contextmanager
def _open(root):
    from core.conversation_framework.native_host import NativeConversationHost

    roots = SimpleNamespace(data_root=root / "data", resource_root=root / "resources")
    roots.data_root.mkdir(exist_ok=True, parents=True)
    roots.resource_root.mkdir(exist_ok=True)
    with closing(NativeConversationHost(roots=roots, model_options=lambda: (), tool_options=lambda: (),
                                        gateway=None, enable_plugin_mcp=False)) as host:
        yield host


def _call(host, action, payload=None, *, scope=SCOPE, epoch="candidate", phase=None, control=False):
    operation = PREFIX + action
    payload = {} if payload is None else payload
    packet = dict(scope, identity_epoch=epoch, operation=operation, payload=payload)
    if phase is not None:
        packet["project_plugin_phase"] = phase
    with host.invocation(packet, _control_only=control):
        return host.dispatch(operation, payload)


@contextmanager
def _sequence(root, generation):
    from core.beichen_hub.sequence_protocol.project_navigation_owner import PACKET, ProjectNavigationOwner
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
    from tests.beichen_hub.test_sequence_owned_async import _graph_runtime

    with contextmanager(_graph_runtime)(root / "sequence") as graph:
        access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
        owner = ProjectNavigationOwner(graph.tools, access)

        def call(plugin, action, **payload):
            if action == "register":
                payload["commit_deadline_unix_ms"] = time_ns() // 1_000_000 + 3000
            return owner.dispatch(PACKET.validate_python({"plugin_id": plugin, "action": action,
                "owner_person_id": SCOPE["owner_person_id"], "workspace_id": SCOPE["workspace_id"],
                "identity_epoch": f"sequence-{generation}", "worker_generation": generation, **payload}), nullcontext)

        yield call, SimpleNamespace(tools=graph.tools, access=access)


def _archive(host, source, bound, skill=None):
    host._project_archive.native = lambda action, **_kw: {
        "open": {"path": str(source)}, "bind": {"path": str(bound)},
        "current": {"current": True}, "confirm": {"approved": True},
        "skill_open": {"path": str(skill)},
    }[action]


def _conversion(host, call_sequence, project, *, finish):
    request = {"project_id": project["project_id"], "expected_revision": project["revision"],
               "mutation_id": uuid4().hex, "name": None, "purpose": "Original purpose",
               "directory_access": {item["grant_ref"]: "read_write" for item in project["directories"]}}
    plan = _call(host, "project.plugin.convert", request, phase={"kind": "begin"})
    assert plan["fresh"]
    assert _call(host, "project.plugin.convert", request,
                 phase={"kind": "check", "operation_id": plan["operation_id"], "material": ORIGINAL}) == {"current": True}
    registration = call_sequence(plan["plugin_id"], "register", operation_id=plan["operation_id"],
                                 previous=None, **ORIGINAL)["registration"]
    if finish:
        result = _call(host, "project.plugin.convert", request, phase={"kind": "complete",
            "operation_id": plan["operation_id"], "registration": registration, "withdrawal": None, "access_revision": 0})
        assert result["status"] == "committed"
    return {"request": request, "plan": plan, "registration": registration}


def _seed_w23t03(root):
    from core.conversation_framework.project_archive_codec import encode, navigation
    from core.conversation_framework.storage import canonical
    from core.shared.workbench_control_wire import workbench_conversation_link

    bound = root / "existing-folder"
    bound.mkdir()
    (bound / "README.md").write_bytes(b"Original author file.\n")
    source = root / "legacy.zip"
    source.write_bytes(encode(navigation("Existing archive", "Original purpose", 1, False), {
        "skill.json": canonical(ORIGINAL), "chats.json": canonical({"format": "yichen.project-chat-text.v1",
            "children": ["Storyboard"], "sessions": [{"project": 1, "title": "Existing session", "messages": [
                {"role": "user", "channel": None, "text": "Old question", "turn": 0, "confirmed": False},
                {"role": "assistant", "channel": "final_answer", "text": "Old answer", "turn": 0, "confirmed": True},
            ]}]}),
    }))
    with _open(root) as host, _sequence(root, 1) as (sequence, _):
        _archive(host, source, bound)
        preview = _call(host, "project.plugin.archive.preview_import")
        imported = _call(host, "project.plugin.archive.import", {"preview_ref": preview["preview_ref"], "destination": "bind"})
        assert imported["status"] == "imported"
        session, = host._catalog.state.sessions.values()
        active, pending = [
            _conversion(host, sequence, _call(host, "project.create", {"title": title, "mutation_id": uuid4().hex})["project"],
                        finish=finish)
            for title, finish in (("Old registered project", True), ("Old lost receipt", False))
        ]
        return {"imported": imported, "session": session.model_dump(mode="json"), "active": active, "pending": pending,
                "legacy_link": workbench_conversation_link(SCOPE["workspace_id"], session.project_id,
                                                          session.conversation_id, session.agent_uid)}


def _frozen_entry(action, root):
    """Run only in the isolated child process after selecting the frozen imports."""
    from pydantic import ValidationError
    from core.conversation_framework import FrameworkError
    from core.yichen_llm_workbench.v2.conversations.history import HistoryError

    if action == "seed":
        return _seed_w23t03(root)
    try:
        with _open(root) as host:
            projects = len(host._catalog.state.projects)
            session, = host._catalog.state.sessions.values()
            if action == "reject_bundle":
                _archive(host, root / "new.zip", root / "existing-folder")
                try:
                    _call(host, "project.plugin.archive.preview_import")
                except FrameworkError as error:
                    return {"rejection": error.code, "projects": projects}
                raise AssertionError("The frozen importer admitted a v2 bundle")
            assert action == "open"
            history = host._history.read(session.conversation_id)
            return {"projects": projects, "session_id": session.conversation_id, "title": session.title,
                    "messages": [row["payload"]["text"] for row in history.events if "text" in row["payload"]]}
    except ValidationError as error:
        return {"catalog_rejection": [[list(item["loc"]), item["type"]] for item in error.errors()]}
    except HistoryError as error:
        return {"history_rejection": str(error)}


@pytest.fixture(scope="module")
def frozen_w23t03():
    if not W23T03.is_dir():
        pytest.skip("Exact local W23T03 frozen source export is not retained")
    receipt = (W23T03_EXPORT / "receipt.json").read_bytes()
    assert sha256(receipt).hexdigest() == W23T03_RECEIPT
    recorded = {row["path"]: row["sha256"] for row in json.loads(receipt)["files"]}
    # Pin the involved old owners and codec, not the unrelated contents of the export.
    for name in ("package.json", "core/conversation_framework/storage.py", "core/conversation_framework/native_host.py",
                 "core/conversation_framework/project_archive_codec.py", "core/conversation_framework/project_archive.py",
                 "core/yichen_llm_workbench/v2/conversations/history.py",
                 "core/yichen_llm_workbench/v2/agent_runtime/queue.py",
                 "core/beichen_hub/sequence_protocol/project_navigation_owner.py", "core/shared/workbench_control_wire.py",
                 "tests/beichen_hub/test_sequence_owned_async.py"):
        assert sha256((W23T03 / name).read_bytes()).hexdigest() == recorded[name], name
    assert json.loads((W23T03 / "package.json").read_bytes())["version"] == "0.2.3"
    runner = """
import json, pathlib, runpy, sys
source, probe, action, root = sys.argv[1:]
sys.path.insert(0, source)
import core.conversation_framework.storage as storage
assert pathlib.Path(storage.__file__).resolve().is_relative_to(pathlib.Path(source).resolve())
entry = runpy.run_path(probe)['_frozen_entry']
print(json.dumps(entry(action, pathlib.Path(root))))
"""

    def call(action, root):
        result = subprocess.run([sys.executable, "-I", "-B", "-c", runner, str(W23T03), __file__, action, str(root)],
                                cwd=W23T03, capture_output=True, text=True, timeout=60, check=False)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    return call


def _catalog_path(root):
    return root / "data/conversation_framework/directory.json"


def _history_path(root, cid):
    return root / "data/conversation_framework/history" / cid / "events.jsonl"


def _catalog_bytes(root):
    # Lock files are process-local epoch housekeeping, not user state.
    data = root / "data"
    return {p.relative_to(data).as_posix(): p.read_bytes() for p in data.rglob("*")
            if p.is_file() and p.suffix != ".lock"}


def _copy_data(source, target):
    shutil.copytree(source / "data", target / "data", ignore=shutil.ignore_patterns("*.lock"))


def _version(root):
    return json.loads(_catalog_path(root).read_bytes())["version"]


def _assert_frozen_rejects_v2(frozen, source, target):
    _copy_data(source, target)
    before = _catalog_bytes(target)
    assert [["version"], "literal_error"] in frozen("open", target)["catalog_rejection"]
    assert _catalog_bytes(target) == before


def test_w23t03_keeps_old_ids_folders_transcript_draft_and_real_navigation(tmp_path, frozen_w23t03):
    from core.conversation_framework import FrameworkError
    from core.conversation_framework.session_history import SessionHistoryRequest

    saved = frozen_w23t03("seed", tmp_path)
    session, imported, active, pending = (saved[k] for k in ("session", "imported", "active", "pending"))
    pid, cid = session["project_id"], session["conversation_id"]
    history = _history_path(tmp_path, cid)
    before = _catalog_bytes(tmp_path)
    original_log = history.read_bytes()
    scope = {"project_id": pid, "conversation_id": cid, "owner_epoch": session["owner_epoch"]}
    import_id = imported["project_id"]
    pending_req, pending_plan, pending_proof = (pending[k] for k in ("request", "plan", "registration"))
    active_proof = active["registration"]
    wrong = dict(SCOPE, owner_person_id="other-person", subject_id="other-subject", workspace_id="other-workspace")

    with _open(tmp_path) as stranger:
        with pytest.raises(FrameworkError, match="project_denied"):
            _call(stranger, "project.plugin.convert", pending_req, scope=wrong, phase={"kind": "begin"})
        with pytest.raises(FrameworkError, match="session_link_unavailable"):
            _call(stranger, "session.link.resolve", {"link": saved["legacy_link"]}, scope=wrong)
    assert _catalog_bytes(tmp_path) == before

    with _open(tmp_path) as host, _sequence(tmp_path, 2) as (sequence, _):
        old = host._catalog.state.projects[import_id]
        assert host._catalog.state.sessions[cid].model_dump(mode="json") == session
        assert old.project_plugin.plugin_id == imported["plugin_id"] and not old.project_plugin.directory_access
        bound = tmp_path / "existing-folder"
        _archive(host, tmp_path / "legacy.zip", bound)
        assert _call(host, "project.plugin.archive.inspect_skill", {"project_id": import_id,
                     "expected_revision": old.revision}) == {"status": "unverified", **ORIGINAL}
        grant, = old.directory_grants()
        assert host.directory_authority.resolve_grant(host._native_actor, grant.grant_ref) == bound
        preview = _call(host, "project.plugin.archive.preview_import")
        assert _call(host, "project.plugin.archive.import", {"preview_ref": preview["preview_ref"], "destination": "bind"}) == imported
        legacy = _call(host, "session.link.resolve", {"link": saved["legacy_link"]})
        assert legacy["session"]["session"]["conversation_id"] == cid
        assert legacy["session"]["project_id"] == pid and legacy["session"]["owner_epoch"] == session["owner_epoch"]
        with pytest.raises(FrameworkError, match="session_link_unavailable"):
            _call(host, "session.link.resolve", {"link": saved["legacy_link"][:-32] + uuid4().hex})
        link = _call(host, "session.link.copy", scope)["link"]
        assert len(link) == 51 and _call(host, "session.link.resolve", {"link": link}) == legacy
        assert _catalog_bytes(tmp_path) == before  # No eager migration or writes from either form of link.
        with pytest.raises(FrameworkError, match="native_identity_changed"):
            _call(host, "session.link.resolve", {"link": link}, epoch="stale-epoch")
        assert history.read_bytes() == original_log
        packet = dict(SCOPE, identity_epoch="candidate", operation=PREFIX + "session.history.read",
                      payload={**scope, "mode": "current"})
        with host.invocation(packet):
            page = host._session_history.read(SessionHistoryRequest.model_validate(packet["payload"]))
        assert [event["payload"]["text"] for event in page["events"][:2]] == ["Old question", "Old answer"]

        assert sequence(active["plan"]["plugin_id"], "archive_material", registration=active_proof) == ORIGINAL
        exact = sequence(pending_plan["plugin_id"], "receipt", operation_id=pending_plan["operation_id"], previous=None)
        assert exact == {"state": "registered", "registration": pending_proof}
        lookup = {"operation": "convert", "request": pending_req}
        assert _call(host, "project.plugin.receipt", lookup) == {"status": "pending"}
        retry = _call(host, "project.plugin.convert", pending_req, phase={"kind": "begin"})
        assert not retry["fresh"] and retry["operation_id"] == pending_plan["operation_id"]
        with pytest.raises(FrameworkError, match="skill_conflict"):
            _call(host, "project.plugin.convert", pending_req, phase={"kind": "complete", "operation_id": retry["operation_id"],
                "registration": {**pending_proof, "operation_id": "0" * 64}, "withdrawal": None, "access_revision": 0})
        terminal = _call(host, "project.plugin.convert", pending_req, phase={"kind": "complete", "operation_id": retry["operation_id"],
                          "registration": exact["registration"], "withdrawal": None, "access_revision": 0})
        assert terminal["status"] == "committed"
        _call(host, "session.rename", {"project_id": pid, "conversation_id": cid, "mutation_id": uuid4().hex,
                                      "expected_revision": session["revision"], "title": "Same session after upgrade"})
        host._history.append(cid, event_id=uuid4().hex, kind="message", expected_sequence=page["next_sequence"], payload={
            "role": "user", "text": NEW_TEXT, "message_id": uuid4().hex})

    with _open(tmp_path) as host, _sequence(tmp_path, 3) as (sequence, _):
        assert _call(host, "project.plugin.receipt", lookup, epoch="restarted") == terminal
        assert _call(host, "session.link.copy", scope, epoch="restarted")["link"] == link
        assert _call(host, "session.link.resolve", {"link": link}, epoch="restarted")["session"]["title"] == "Same session after upgrade"
        assert sequence(pending_plan["plugin_id"], "archive_material", registration=pending_proof) == ORIGINAL
    assert history.read_bytes().splitlines()[:-1] == original_log.splitlines()
    assert NEW_TEXT.encode() in history.read_bytes().splitlines()[-1]
    assert (tmp_path / "existing-folder/README.md").read_bytes() == b"Original author file.\n"
    assert _version(tmp_path) == 1
    readable = tmp_path / "legacy-compatible-readback"
    _copy_data(tmp_path, readable)
    assert frozen_w23t03("open", readable)["title"] == "Same session after upgrade"


def test_w23t03_fails_closed_on_new_catalog_and_old_snapshot_still_opens(tmp_path, frozen_w23t03):
    from pydantic import ValidationError
    from core.conversation_framework import FrameworkError
    from core.conversation_framework.project_archive_codec import encode, navigation_v2
    from core.conversation_framework.storage import canonical

    saved = frozen_w23t03("seed", tmp_path)
    cid = saved["session"]["conversation_id"]
    clone = tmp_path / "untouched-cold-snapshot"
    _copy_data(tmp_path, clone)
    old = _catalog_bytes(tmp_path)

    html = b"<!doctype html><title>Synthetic only</title>"
    manifest = [{"page_id": "demo", "title": "Demo", "entry": "index.html",
                 "assets": [{"path": "index.html", "sha256": sha256(html).hexdigest()}]}]
    bundle = tmp_path / "new.zip"
    bundle.write_bytes(encode(navigation_v2("Next project", "V2", 1, False, [], manifest), {"pages/demo/index.html": html}))
    assert frozen_w23t03("reject_bundle", tmp_path)["rejection"] == "conversation.framework.project_plugin_archive_invalid"
    assert _catalog_bytes(tmp_path) == old

    with _open(tmp_path) as host:
        _archive(host, bundle, tmp_path / "existing-folder")
        preview = _call(host, "project.plugin.archive.preview_import")
        assert preview["pages"][0]["page_id"] == "demo"
        new = _call(host, "project.plugin.archive.import", {"preview_ref": preview["preview_ref"], "destination": "bind"})
        assert new["status"] == "imported"
    page_clone = tmp_path / "page-only"
    _copy_data(tmp_path, page_clone)
    assert _version(page_clone) == 2
    _assert_frozen_rejects_v2(frozen_w23t03, page_clone, tmp_path / "frozen-page-probe")
    page_only = _catalog_bytes(tmp_path)
    with _open(tmp_path) as host:
        def page_scope(action, payload, *, timeout):
            assert action == "project.pages.current" and payload == {}
            return {"current": True}

        host._native_request = page_scope
        request = {"project_id": new["project_id"], "plugin_id": new["plugin_id"],
                   "expected_revision": host._catalog.state.projects[new["project_id"]].revision}
        page, = _call(host, "project.plugin.pages.list", request, epoch="restarted")["pages"]
        assert page["page_id"] == "demo"
        resolved = _call(host, "project.plugin.pages.resolve", {**request, "page_id": "demo",
                         "page_revision": page["revision"]}, epoch="restarted")
        assert b64decode(resolved["assets"][0]["bytes_base64"], validate=True) == html
        with pytest.raises(FrameworkError, match="revision_conflict"):
            _call(host, "project.plugin.skill_limit.set", {"expected_revision": 1, "limit": 2}, epoch="restarted")
        assert _catalog_bytes(tmp_path) == page_only
        assert _call(host, "project.plugin.skill_limit.set", {"expected_revision": 0, "limit": 2}, epoch="restarted")["revision"] == 1

    assert page_only["conversation_framework/directory.json"] != old["conversation_framework/directory.json"]
    assert any(k.startswith("conversation_framework/project-pages/") for k in page_only)
    candidate = _catalog_bytes(tmp_path)
    assert candidate == {**page_only, "conversation_framework/directory.json": _catalog_path(tmp_path).read_bytes()}
    _assert_frozen_rejects_v2(frozen_w23t03, tmp_path, tmp_path / "frozen-limit-probe")
    assert _catalog_bytes(tmp_path) == candidate
    restored = frozen_w23t03("open", clone)
    assert restored["session_id"] == cid and restored["messages"] == ["Old question", "Old answer"]
    assert _history_path(clone, cid).read_bytes() == _history_path(tmp_path, cid).read_bytes()

    _witness_bound_skill_write(page_clone, tmp_path, new, frozen_w23t03)

    # Test the candidate's own unknown-envelope behavior, on a separate parsed fixture.
    future = tmp_path / "future-version"
    _copy_data(tmp_path, future)
    unknown = {**json.loads(_catalog_path(future).read_bytes()), "version": 99}
    _catalog_path(future).write_bytes(canonical(unknown))
    fault = _catalog_bytes(future)
    with pytest.raises(ValidationError, match="literal_error"):
        with _open(future):
            pytest.fail("Unknown catalog version must not silently initialize a new catalog")
    assert _catalog_bytes(future) == fault


def test_w23t03_mixed_history_is_append_only_and_old_snapshot_still_opens(tmp_path, frozen_w23t03):
    from core.yichen_llm_workbench.v2.agent_runtime.queue import empty_queue, queue_event
    from core.yichen_llm_workbench.v2.conversations.history import HistoryError, _encode_event

    saved = frozen_w23t03("seed", tmp_path)
    cid = saved["session"]["conversation_id"]
    original = _history_path(tmp_path, cid).read_bytes()
    restored = tmp_path / "pre-upgrade-restore"
    _copy_data(tmp_path, restored)

    entry = {"entry_id": uuid4().hex, "turn_id": uuid4().hex, "turn_epoch": uuid4().hex, "text": "Still queued",
             "model_option_ref": None, "attachment_ids": [], "_question_ui": True, "_owner": {
                 "subject_id": SCOPE["subject_id"], "owner_epoch": saved["session"]["owner_epoch"], "revision": None,
             }}
    with _open(tmp_path) as host:
        count, _, _ = host._history.locate(cid)
        queued = host._history.append(cid, event_id=uuid4().hex, kind="queue.state", expected_sequence=count,
                                      payload=queue_event(empty_queue(), [entry], paused=True, record=entry))
        message = host._history.append(cid, event_id=uuid4().hex, kind="message", expected_sequence=count + 1,
                                      payload={"role": "user", "text": NEW_TEXT})
        assert (queued["version"], message["version"]) == (2, 1)

    changed = _history_path(tmp_path, cid).read_bytes()
    assert changed.startswith(original)
    with _open(tmp_path) as host:
        assert host._history.read(cid, after_sequence=count).events == (queued, message)
        assert host._history.queue_snapshot(cid, preview=False) == {"revision": 1, "paused": True, "entries": [entry]}
    rejected = tmp_path / "frozen-probe"
    _copy_data(tmp_path, rejected)
    assert frozen_w23t03("open", rejected) == {"history_rejection": "conversation.history_invalid"}
    assert _history_path(rejected, cid).read_bytes() == changed
    assert frozen_w23t03("open", restored)["messages"] == ["Old question", "Old answer"]
    assert _history_path(restored, cid).read_bytes() == original

    invalid = tmp_path / "future-history"
    _copy_data(tmp_path, invalid)
    path = _history_path(invalid, cid)
    future = _encode_event({**message, "version": 99, "sequence": count + 3, "event_id": uuid4().hex})
    path.write_bytes(changed + future)
    with _open(invalid) as host:
        with pytest.raises(HistoryError, match="conversation.history_invalid"):
            host._history.read(cid)
        with pytest.raises(HistoryError, match="conversation.history_invalid"):
            host._history.append(cid, event_id=uuid4().hex, kind="message", payload={}, expected_sequence=count + 3)
    assert path.read_bytes() == changed + future


def _witness_bound_skill_write(root, sequence_root, project, frozen):
    from core.beichen_hub.sequence_protocol.project_bound_skills import PACKET, ProjectBoundSkills
    from core.conversation_framework import FrameworkError
    from core.conversation_framework.storage import canonical
    from core.shared.project_bound_skill_wire import PROJECT_SKILL_LIMIT_MAX

    skill = root / "complete-skill.zip"
    with ZipFile(skill, "w") as archive:
        archive.writestr("fixture-guide/SKILL.md", b"---\nname: fixture-guide\ndescription: Synthetic instructions.\n---\n\nRead the reference.\n")
        archive.writestr("fixture-guide/references/example.md", b"A synthetic reference.\n")
    operations = []

    def connect(host, graph, epoch, generation):
        _archive(host, None, None, skill=skill)
        original = ProjectBoundSkills(graph.tools, lambda: graph.access, host.root, SCOPE["owner_person_id"])

        def native(action, payload, *, timeout=30):
            if action == "project.archive.current":
                return {"current": True}
            assert action == "project.archive.bound_skills"
            kind = payload["action"]
            operations.append(kind)
            packet = {**SCOPE, **payload, "identity_epoch": epoch, "worker_generation": generation}
            if kind == "bound_register":
                packet["commit_deadline_unix_ms"] = time_ns() // 1_000_000 + 3000
            result = original.dispatch(PACKET.validate_python(packet), nullcontext)
            return {} if kind == "bound_register" else result  # Owner committed, original acknowledgement lost.

        host._native_request = native

    pid = project["project_id"]
    with _open(root) as host, _sequence(sequence_root, 2) as (_, graph):
        connect(host, graph, "candidate", 2)
        add = {"project_id": pid, "plugin_id": project["plugin_id"], "mutation_id": uuid4().hex,
               "expected_revision": host._catalog.state.projects[pid].revision}
        with pytest.raises(FrameworkError, match="project_plugin_archive_skill_result_unknown"):
            _call(host, "project.plugin.skill.add", add)

    pending = _catalog_bytes(root)
    assert _version(root) == 2
    _assert_frozen_rejects_v2(frozen, root, root / "frozen-pending-probe")
    assert _catalog_bytes(root) == pending
    # Copy, then recreate the version byte of a pre-migration development
    # catalog. Original Skill bytes and the real Sequence receipt stay pinned.
    dev_root = root / "pre-migration-development"
    _copy_data(root, dev_root)
    dev_catalog = {**json.loads(_catalog_path(dev_root).read_bytes()), "version": 1}
    _catalog_path(dev_root).write_bytes(canonical(dev_catalog))
    dev_before = _catalog_bytes(dev_root)
    frozen_dev_probe = dev_root / "frozen-probe"
    _copy_data(dev_root, frozen_dev_probe)
    assert frozen("open", frozen_dev_probe)["catalog_rejection"] == [[[], "value_error"]]
    with _open(dev_root) as host:
        assert host._catalog.state.projects[pid].project_plugin_pending is not None
        assert _catalog_bytes(dev_root) == dev_before

    # The actual v2 write reopens and resolves this owner effect only once.
    with _open(root) as host, _sequence(sequence_root, 3) as (_, graph):
        connect(host, graph, "restarted", 3)
        assert _call(host, "project.plugin.skill.receipt", {"action": "add", "request": add}, epoch="restarted")["status"] == "committed"
        assert host._catalog.state.projects[pid].project_plugin.archive_skills[0].name == "fixture-guide"
    assert operations == ["bound_stage", "bound_register", "bound_receipt"]
    written = _catalog_bytes(root)
    private_material, = [raw for path, raw in written.items() if path.startswith("project_bound_skill_material/")]
    assert private_material == skill.read_bytes()
    _assert_frozen_rejects_v2(frozen, root, root / "frozen-committed-probe")
    assert _catalog_bytes(root) == written
    dev_saved = root / "pre-migration-development-committed"
    _copy_data(root, dev_saved)
    _catalog_path(dev_saved).write_bytes(canonical({
        **json.loads(_catalog_path(dev_saved).read_bytes()), "version": 1,
        "project_skill_limit": 2, "project_skill_limit_revision": 4,
    }))
    dev_saved_before = _catalog_bytes(dev_saved)
    bounds = {"minimum": 1, "maximum": PROJECT_SKILL_LIMIT_MAX}
    with _open(dev_saved) as host:
        assert _call(host, "project.plugin.skill_limit.get") == {"limit": 2, "revision": 4, **bounds}
        assert host._catalog.state.projects[pid].project_plugin.archive_skills[0].name == "fixture-guide"
        assert _catalog_bytes(dev_saved) == dev_saved_before
        assert _call(host, "project.plugin.skill_limit.set", {"expected_revision": 4, "limit": 1}) == {
            "limit": 1, "revision": 5, **bounds,
        }
    with _open(dev_saved) as host:
        assert _version(dev_saved) == 2
        assert _call(host, "project.plugin.skill_limit.get") == {"limit": 1, "revision": 5, **bounds}
        assert host._catalog.state.projects[pid].project_plugin.archive_skills[0].name == "fixture-guide"
    assert written == _catalog_bytes(root)
