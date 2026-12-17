from contextlib import nullcontext
from hashlib import sha256
from io import BytesIO
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
from threading import Event
from time import time_ns
from types import SimpleNamespace
from uuid import uuid4
from zipfile import ZIP_DEFLATED, ZipFile

import pytest

from core.beichen_hub.contracts import ActorKind, EventType, SessionScope
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
from core.beichen_hub.sequence_protocol.material_execution import material_execution_ref
from core.beichen_hub.sequence_protocol.package_archive import read_archive
from core.beichen_hub.sequence_protocol.project_bound_skills import PACKET, ProjectBoundSkills, ProjectSkillDisclosure
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.sequence_protocol.shared_skill_materials import SharedSkillMaterials
from core.beichen_hub.sequence_protocol.standard_skill_package import from_standard_skill_archive
from core.conversation_framework import FrameworkError
from core.conversation_framework.project_bound_skills import capture_archive_skills, check_archive_skill_capacity
from core.conversation_framework.storage import MutationRecord
from core.shared.project_bound_skill_wire import PROJECT_SKILL_STORAGE, skill_package
from tests.beichen_hub.test_sequence_owned_async import graph  # noqa: F401
from tests.conversation_framework.test_project_plugin_native_phases import PREFIX, frame
from tests.yichen_llm_workbench.test_conversation_engineering import native  # noqa: F401


OWNER, SUBJECT, WORKSPACE = "local-person", "native-engineering-test", "workspace"


def standard_zip(name):
    archive = BytesIO()
    with ZipFile(archive, "w", compression=ZIP_DEFLATED) as output:
        output.writestr(f"{name}/SKILL.md", f"---\nname: {name}\ndescription: Inspect the project notes.\n"
                        "allowed-tools: shell\n---\n\nRead references/notes.md.\n")
        output.writestr(f"{name}/references/notes.md", b"Only the accepted project may read this.\n")
        output.writestr(f"{name}/scripts/example.py", b"raise RuntimeError('passive fixture')\n")
    return archive.getvalue()


@pytest.mark.parametrize(("excluded", "source"), [
    ("core.yichen_llm_workbench", "from core.beichen_hub.sequence_protocol.project_bound_skills import ProjectBoundSkills"),
    ("core.beichen_hub", "from core.conversation_framework.project_bound_skills import _details; "
                         "assert _details(bytes.fromhex(sys.argv[3]))['name'] == 'frozen-fixture'"),
])
def test_each_sidecar_path_has_no_runtime_import_of_its_frozen_exclusion(excluded, source):
    probe = """
import importlib.abc
import sys
class Exclude(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path=None, target=None):
        if fullname == sys.argv[1] or fullname.startswith(sys.argv[1] + '.'):
            raise ModuleNotFoundError(fullname, name=fullname)
sys.meta_path.insert(0, Exclude())
exec(sys.argv[2])
assert sys.argv[1] not in sys.modules
"""
    result = subprocess.run([sys.executable, "-B", "-c", probe, excluded, source, standard_zip("frozen-fixture").hex()],
                            cwd=Path(__file__).parents[2], capture_output=True, timeout=15)
    assert result.returncode == 0, result.stderr.decode("utf-8", errors="replace")


@pytest.fixture
def project(native, graph, tmp_path, monkeypatch):
    host, gateway, invoke, _ = native
    source = tmp_path / "complete.zip"
    folder = tmp_path / "author-project"
    folder.mkdir()
    (folder / "keep.txt").write_bytes(b"author-owned data")
    gateway.selected = folder
    pick = invoke(PREFIX + "directory.select", request_id=uuid4().hex)
    created = frame(host, "plugin.create", {"mutation_id": uuid4().hex, "title": "Complete Skill project",
                    "purpose": "Use this project", "directory_selections": {pick["directory_selection_ref"]: "read"}})
    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    scope = {"owner_person_id": OWNER, "subject_id": SUBJECT, "workspace_id": WORKSPACE,
             "identity_epoch": "fixture", "worker_generation": 1}
    owner = ProjectBoundSkills(graph.tools, lambda: access, host.root, OWNER)
    calls, lost = [], set()
    original = host._native_request

    def call(action, payload, *, timeout=30.0):
        calls.append(action if action != "project.archive.bound_skills" else payload["action"])
        if action == "project.archive.skill_open":
            return {"path": str(source)}
        if action == "project.archive.confirm":
            return {"approved": True}
        if action == "project.archive.current":
            return {"current": True}
        if action != "project.archive.bound_skills":
            return original(action, payload, timeout=timeout)
        enriched = {**scope, **payload}
        if payload["action"] in {"bound_register", "bound_withdraw"}:
            enriched["commit_deadline_unix_ms"] = time_ns() // 1_000_000 + 3000
        result = owner.dispatch(PACKET.validate_python(enriched), nullcontext)
        if payload["action"] in lost:
            raise RuntimeError("simulated original owner response lost")
        return result

    monkeypatch.setattr(host, "_native_request", call)
    return SimpleNamespace(host=host, owner=owner, source=source, folder=folder, calls=calls, lost=lost,
                           access=access, pid=created["project_id"], plugin=created["plugin_id"], scope=scope)


def live(env):
    return env.host._catalog.state.projects[env.pid]


def mutation(env, **extra):
    return {"project_id": env.pid, "plugin_id": env.plugin, "expected_revision": live(env).revision,
            "mutation_id": uuid4().hex, **extra}


def local_event(**scope_changes):
    trusted = {"owner_id": OWNER, "principal_id": SUBJECT, "workspace_id": WORKSPACE,
               "desktop_session_id": "native-test", "desktop_worker_generation": 1, **scope_changes}
    source = SimpleNamespace(adapter="native_frontend", instance_id="native-default", module_id="native.interaction.main",
        metadata={"beichen_trusted_host_scope": trusted, "source": {"metadata": {"workspace_id": trusted["workspace_id"]}}})
    return SimpleNamespace(source=source, actor=SimpleNamespace(kind=ActorKind.USER, external_id=trusted["principal_id"]),
        session=SimpleNamespace(scope=SessionScope.DIRECT, session_id="native-test"), direct_user_interaction=True,
        event_type=EventType.MESSAGE)


def view(env):
    return frame(env.host, "plugin.view", {"project_id": env.pid})


def test_reopened_catalog_serves_attached_reference_only_with_current_project(project, graph, monkeypatch):
    from core.beichen_hub.errors import HubRuntimeError
    from core.beichen_hub.sequence_protocol.skill_resources import SkillResourceReader

    env = project
    env.source.write_bytes(standard_zip("restored-notes"))
    assert frame(env.host, "plugin.skill.add", mutation(env))["status"] == "committed"
    [saved] = live(env).project_plugin.archive_skills
    package = saved.registration.skill.package_id
    head = graph.tools.read_current_owned_head(package, ToolBindingKind.SKILL)
    after = ProjectBoundSkills(graph.tools, lambda: env.access, env.host.root, OWNER)
    event = local_event()
    event.event_id = "synthetic-current-event"
    context = SimpleNamespace(event_id=event.event_id, root_event=event, source=event.source, actor=event.actor,
        session=event.session, is_cancelled=lambda: False, read_payload_budget_bytes=lambda limit: limit)
    request = SimpleNamespace(skill_candidate_id=head.candidate_id, binding_ref=package,
                              sha256=head.definition.binding.definition_hash, version=head.definition.binding.version)
    monkeypatch.setattr(graph.skill.service, "current_skill_material", lambda _ctx: request)
    reader = SkillResourceReader(graph.tools, graph.skill)
    with pytest.raises(HubRuntimeError):
        reader.execute({"path": "references/notes.md"}, context)
    monkeypatch.setattr(graph.skill, "_current_use", lambda d, c: after.allow_managed_use(d, c, graph.skill.service))
    assert reader.execute({"path": "references/notes.md"}, context)["text"] == "Only the accepted project may read this.\n"
    with pytest.raises(ValueError, match="accepted project binding"):
        material_execution_ref(head.definition, head.manifest)


def test_workbench_project_skill_rechecks_live_switches_without_reloading_each_file_per_switch(
        project, graph, monkeypatch):
    from core.beichen_hub.capabilities import tool_package_author

    project.source.write_bytes(standard_zip("project-guide"))
    frame(project.host, "plugin.skill.add", mutation(project))
    saved, = live(project).project_plugin.archive_skills
    package = saved.registration.skill.package_id
    shared = SharedSkillMaterials(SimpleNamespace(
        tool_package_author=graph.tools, sequence_resources_access=project.access,
        managed_skill_owner=graph.skill, project_bound_skills=project.owner))
    scope = dict(owner_person_id=OWNER, subject_id=SUBJECT, workspace_id=WORKSPACE,
                 identity_epoch="fixture", project_id=project.pid, conversation_id=uuid4().hex,
                 owner_epoch=0, workbench_worker="live-test-worker")
    offered = shared.handle("skill_offer", {"scope": scope}, Event())
    item, = [row for row in offered["offers"] if row["pin"]["package_id"] == package]
    packet = {"scope": scope, "pin": item["pin"]}
    loads = []
    original_load = tool_package_author.load_tool_candidate

    def counted(store, candidate):
        loads.append(candidate)
        return original_load(store, candidate)

    monkeypatch.setattr(tool_package_author, "load_tool_candidate", counted)
    assert shared.handle("skill_check", packet, Event())["state"] == "available"
    assert shared.handle("skill_offer", {"scope": scope}, Event())["offers"] == offered["offers"]
    # One fresh read at each end of check, then an independent offer, not a time-based cache.
    assert loads == [graph.tools.registered_candidate(package)] * 3

    target = CallerAccessTarget(kind="skill", id=package)
    original_current = graph.tools.registration_still_current

    def revoke_during_inspection(head):
        monkeypatch.setattr(graph.tools, "registration_still_current", original_current)
        project.access.set_flags(operation_id=uuid4().hex, actor_id="owner", caller="native_admin",
            target=target, flags={"beichen": False, "workbench": False}, expected_revision=item["revision"],
            authorize=lambda *_: True)
        return original_current(head)

    monkeypatch.setattr(graph.tools, "registration_still_current", revoke_during_inspection)
    assert shared.handle("skill_check", packet, Event()) == {"state": "unavailable"}
    assert all(row["pin"]["package_id"] != package
               for row in shared.handle("skill_offer", {"scope": scope}, Event())["offers"])


def test_confirmed_add_recovers_exactly_once_and_only_original_project_can_read(project, graph):
    env, data = project, standard_zip("private-instructions")
    host, pid = env.host, env.pid
    env.source.write_bytes(data)
    base, grants = live(env).project_plugin.directory_access.copy(), live(env).directory_grants()
    add = mutation(env)
    lookup = {"action": "add", "request": add}
    assert frame(host, "plugin.skill.receipt", lookup) == {"status": "unknown"}
    assert "project.archive.skill_open" not in env.calls and "bound_register" not in env.calls
    op = PREFIX + "plugin.skill.add"
    with pytest.raises(FrameworkError, match="native_operation_denied"):
        with host.invocation(dict(**{k: env.scope[k] for k in ("owner_person_id", "subject_id", "workspace_id", "identity_epoch")},
                                  operation=op, payload=add), _control_only=True):
            pytest.fail("Project Skill management was reachable from control")

    env.lost.add("bound_register")
    with pytest.raises(FrameworkError, match="archive_skill_result_unknown"):
        frame(host, "plugin.skill.add", add)
    assert live(env).project_plugin.archive_skills == []
    assert view(env)["skill_change_pending"] == lookup
    with pytest.raises(FrameworkError, match="operation_pending"):
        frame(host, "rename", {
            "project_id": pid, "expected_revision": live(env).revision, "title": "Competing name", "mutation_id": uuid4().hex})
    package, = [item.capability_id for item in graph.registry.directory_inventory() if item.capability_id.startswith(
        "user.tools.imported_agent_skill.s_yichen_project_" + env.plugin)]
    assert not env.owner.allowed_beichen([package], local_event())
    with pytest.raises(FrameworkError, match="archive_skill_result_unknown"):
        frame(host, "plugin.skill.add", add)
    assert env.calls.count("bound_register") == env.calls.count("project.archive.confirm") == 1

    receipt = frame(host, "plugin.skill.receipt", lookup)
    assert receipt["status"] == "committed" and "skill_change_pending" not in view(env)
    assert frame(host, "plugin.skill.receipt", lookup) == receipt
    assert frame(host, "plugin.skill.add", add) == receipt
    assert env.calls.count("bound_register") == 1 and env.calls.count("bound_receipt") == 1
    item, = live(env).project_plugin.archive_skills
    assert item.registration.skill.package_id == package and item.archive_sha256 == sha256(data).hexdigest()
    assert live(env).project_plugin.directory_access == base and live(env).directory_grants() == grants
    assert live(env).project_plugin.registration is None and live(env).project_plugin.skill_access_revision is None
    assert view(env)["binding"]["archive_skills"] == [{"slot": "skill-1", "name": "private-instructions",
        "registration_status": "current", "bound": True, "current": True, "beichen_available": True,
        "workbench_available": True}]
    head = graph.tools.read_current_owned_head(package, ToolBindingKind.SKILL)
    with pytest.raises(ValueError, match="accepted project binding"):
        material_execution_ref(head.definition, head.manifest)
    assert (env.folder / "keep.txt").read_bytes() == b"author-owned data"

    disclose = ProjectSkillDisclosure(env.owner, None)
    assert disclose(capability_id=package, run_id="root", root_event=local_event())
    assert not disclose(capability_id=package, run_id="root", root_event=local_event(principal_id="visitor"))
    assert not disclose(capability_id=package, run_id="root", root_event=local_event(workspace_id="wrong"))
    ordinary = local_event()
    ordinary.source.metadata.pop("beichen_trusted_host_scope")
    assert not disclose(capability_id=package, run_id="root", root_event=ordinary)
    catalog = graph.context().catalog_snapshot
    assert package in {item.capability_id for item in catalog.capabilities}
    assert package not in {item.capability_id for item in env.access.default_tools(catalog).capabilities}
    assert package in {item.capability_id for item in env.access.default_tools(
        catalog, contextual_capability_ids=frozenset((package,))).capabilities}
    assert not env.access.allows("workbench", CallerAccessTarget(kind="skill", id=package), "modify")

    app = SimpleNamespace(tool_package_author=graph.tools, sequence_resources_access=env.access,
                          managed_skill_owner=graph.skill, project_bound_skills=env.owner)
    shared = SharedSkillMaterials(app)
    scope = {"owner_person_id": OWNER, "subject_id": SUBJECT, "workspace_id": WORKSPACE,
             "identity_epoch": "fixture", "project_id": pid, "conversation_id": uuid4().hex,
             "owner_epoch": 0, "workbench_worker": "live-test-worker"}
    offered = shared.handle("skill_offer", {"scope": scope}, Event())
    offer, = [row for row in offered["offers"] if row["pin"]["package_id"] == package]
    request = {"scope": scope, "pin": offer["pin"]}
    assert shared.handle("skill_check", request, Event())["state"] == "available"
    active = dict(request, child_execution_id="interactive-" + uuid4().hex, revision=offer["revision"])
    assert shared.handle("skill_activate", active, Event())["material"].strip() == "Read references/notes.md."
    assert shared.handle("skill_read", dict(active, path="references/notes.md", start_line=1), Event())["state"] == "available"
    assert shared.handle("skill_read", dict(active, path="../outside.txt", start_line=1), Event()) == {"state": "unavailable"}
    assert shared.handle("skill_check", dict(request, scope={**scope, "project_id": uuid4().hex}), Event()) == {
        "state": "unavailable"}
    assert shared.dependency_pin(package) is None

    op, params = PREFIX + "plugin.view", {"project_id": pid}
    with host.invocation({"owner_person_id": OWNER, "subject_id": SUBJECT, "workspace_id": WORKSPACE,
                          "identity_epoch": "fixture", "operation": op, "payload": params}):
        assert capture_archive_skills(host, host._request_actor(), live(env)) == [("skill-1", data)]
    assert env.source.read_bytes() == data


def test_original_multi_skill_write_rolls_back_all_heads_and_never_replays_receipt(project, graph, monkeypatch):
    env, host = project, project.host
    assert frame(host, "plugin.skill_limit.set", {"limit": 2, "expected_revision": 0})["limit"] == 2
    batch = [("skill-1", standard_zip("sample-one")), ("skill-2", standard_zip("sample-two"))]
    sources = [{"slot": slot, "sha256": sha256(raw).hexdigest()} for slot, raw in batch]
    origin = sha256(b"original import witness").hexdigest()
    common = {**env.scope, "project_id": env.pid, "plugin_id": env.plugin, "sources": sources, "origin_ref": origin}
    marker = MutationRecord(operation=PREFIX + "plugin.archive.import", request_sha256=origin,
        project_id=env.pid, state="preparing", response={"phase": "skills", "plugin_id": env.plugin, "skills": sources})
    with host._guard:
        host._record_mutation(origin, marker)
    payload_dir = host.root.parent / PROJECT_SKILL_STORAGE / env.plugin / origin
    payload_dir.mkdir(parents=True)
    for slot, raw in batch:
        (payload_dir / f"{slot}.zip").write_bytes(raw)
    install = {**common, "action": "bound_stage"}
    with pytest.raises(ValueError, match="not pending"):
        env.owner.dispatch(PACKET.validate_python({**install, "subject_id": "visitor"}), nullcontext)
    assert env.owner.dispatch(PACKET.validate_python(install), nullcontext) == {"state": "staged"}
    inserts = []
    original = graph.tools._insert_registration

    def lose_second(*args, **kwargs):
        inserts.append(args[2].package_id)
        if len(inserts) == 2:
            raise sqlite3.OperationalError("simulated failure inside the original owner transaction")
        return original(*args, **kwargs)

    monkeypatch.setattr(graph.tools, "_insert_registration", lose_second)
    register = PACKET.validate_python({**common, "action": "bound_register",
                                      "commit_deadline_unix_ms": time_ns() // 1_000_000 + 3000})
    with pytest.raises(sqlite3.OperationalError):
        env.owner.dispatch(register, nullcontext)
    heads = [skill_package(env.plugin, slot, origin) for slot, _ in batch]
    assert inserts == heads and not any(graph.tools.registered_candidate(head) for head in heads)
    receipt = PACKET.validate_python({**common, "action": "bound_receipt", "worker_generation": 2})
    reopened = ProjectBoundSkills(graph.tools, lambda: env.access, host.root, OWNER)
    assert reopened.dispatch(receipt, nullcontext) == {"state": "unknown"}
    assert inserts == heads and not live(env).project_plugin.archive_skills


@pytest.mark.parametrize("final_action", ["release", "delete"])
def test_local_limit_never_detaches_existing_and_final_operation_withdraws_exact_controlled_heads(project, graph, final_action):
    env, host = project, project.host
    assert frame(host, "plugin.skill_limit.get", {}) == {"limit": 1, "revision": 0, "minimum": 1, "maximum": 8}
    with pytest.raises(FrameworkError, match="archive_skill_limit_exceeded"):
        check_archive_skill_capacity(host, [None, None])
    with pytest.raises(FrameworkError, match="revision_conflict"):
        frame(host, "plugin.skill_limit.set", {"limit": 9, "expected_revision": 0})
    assert frame(host, "plugin.skill_limit.set", {"limit": 2, "expected_revision": 0})["revision"] == 1
    archives = [standard_zip("first-skill"), standard_zip("second-skill")]
    ordinary, files = from_standard_skill_archive(read_archive(archives[0]))
    _, ordinary_path = graph.tools.store.save_tool_candidate(ordinary, materials=files, required_paths=list(files))
    graph.call("beichen_tools_register_package", {"candidate_id": ordinary_path.name})
    for data in archives:
        env.source.write_bytes(data)
        assert frame(host, "plugin.skill.add", mutation(env))["status"] == "committed"
    first, second = live(env).project_plugin.archive_skills
    assert frame(host, "plugin.skill_limit.set", {"limit": 1, "expected_revision": 1})["revision"] == 2
    assert live(env).project_plugin.archive_skills == [first, second]
    picks = env.calls.count("project.archive.skill_open")
    with pytest.raises(FrameworkError, match="archive_skill_limit_exceeded"):
        frame(host, "plugin.skill.add", mutation(env))
    assert env.calls.count("project.archive.skill_open") == picks
    metadata = mutation(env, name="Amended", purpose="Keep the actual packages", mode="metadata_only")
    assert frame(host, "plugin.update", metadata, project_plugin_phase={"kind": "begin"})["status"] == "committed"
    assert live(env).project_plugin.archive_skills == [first, second]

    remove = mutation(env, slot="skill-1")
    removed = frame(host, "plugin.skill.remove", remove)
    assert removed["status"] == "committed"
    by_handle = int(os.name == "nt")
    assert removed["private_material_cleanup"] == {"removed": by_handle, "absent": 0, "retained": 1 - by_handle}
    assert live(env).project_plugin.archive_skills == [second]
    assert graph.tools.registered_candidate(first.registration.skill.package_id) is None
    assert graph.tools.registered_candidate(second.registration.skill.package_id) is not None
    assert env.source.read_bytes() == archives[-1]
    first_copy = host.root.parent / PROJECT_SKILL_STORAGE / env.plugin / first.origin_ref / "skill-1.zip"
    assert not first_copy.exists() if by_handle else first_copy.read_bytes() == archives[0]

    request = mutation(env, **({"confirm_internal_only": True} if final_action == "delete" else {}))
    begin = frame(host, "plugin." + final_action, request, project_plugin_phase={"kind": "begin"})
    assert begin["effect"] == "none" and begin["status"] == "pending"
    phase = {"kind": "complete", "operation_id": begin["operation_id"],
             "registration": None, "access_revision": None, "withdrawal": None}
    retired = frame(host, "plugin." + final_action, request, project_plugin_phase=phase)
    assert retired["status"] == "committed"
    assert retired["private_material_cleanup"] == {"removed": by_handle, "absent": 0, "retained": 1 - by_handle}
    assert graph.tools.registered_candidate(second.registration.skill.package_id) is None
    assert graph.tools.registered_candidate(ordinary.package_id) == ordinary_path.name
    assert ((env.pid in host._catalog.state.projects and live(env).project_plugin is None)
            if final_action == "release" else env.pid not in host._catalog.state.projects)
    assert (env.folder / "keep.txt").read_bytes() == b"author-owned data"
