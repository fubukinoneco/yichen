from contextlib import contextmanager, nullcontext
from time import time_ns
import pytest

from core.beichen_hub.capabilities.tool_package_storage import load_tool_candidate
from core.beichen_hub.sequence_protocol.package import ProtocolPackageStore
from core.beichen_hub.sequence_protocol.project_plugin_navigation import prepare_project_plugin_navigation
from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill

from .test_sequence_owned_async import _graph_runtime, graph  # noqa: F401


PLUGIN_ID = "410eb80b40fe4207805cb8b187e6bdc3"


def test_navigation_uses_original_skill_format_and_keeps_model_text_passive():
    body = '---\nallowed-tools: shell\n---\n\nRead `control/templates` on demand.'
    definition, materials = prepare_project_plugin_navigation(
        PLUGIN_ID, summary='Find the "绘画" project entrypoints', navigation=body,
    )

    skill = read_owned_standard_skill(definition, materials)
    assert skill is not None
    assert skill.metadata == {
        "name": f"yichen-project-{PLUGIN_ID}",
        "description": 'Find the "绘画" project entrypoints',
    }
    assert skill.body.strip() == body
    assert len(materials) == 1


def test_edit_changes_exact_version_not_registration_identity():
    before, _ = prepare_project_plugin_navigation(PLUGIN_ID, summary="Index", navigation="Use templates/a.md")
    after, _ = prepare_project_plugin_navigation(PLUGIN_ID, summary="New title", navigation="Use templates/b.md")

    assert before.package_id == after.package_id
    assert before.version != after.version


def test_navigation_round_trips_through_sequence_candidate_store(tmp_path):
    definition, materials = prepare_project_plugin_navigation(
        PLUGIN_ID, summary="Index", navigation="Read the template index before submitting.",
    )
    store = ProtocolPackageStore(tmp_path / "packages")
    manifest, path = store.save_tool_candidate(definition, materials=materials, required_paths=list(materials))

    actual_definition, actual_manifest, raw = load_tool_candidate(store, path.name)
    assert (actual_definition, actual_manifest) == (definition, manifest)
    assert {name: raw[name] for name in materials} == materials


def test_navigation_is_admitted_by_original_sequence_author(graph):
    definition, materials = prepare_project_plugin_navigation(
        PLUGIN_ID, summary="Project entrypoints", navigation="Read the existing project README and template directory.",
    )
    _, candidate = graph.tools.store.save_tool_candidate(definition, materials=materials, required_paths=list(materials))
    assert graph.tools.registered_candidate(definition.package_id) is None
    registration = graph.call("beichen_tools_register_package", {"candidate_id": candidate.name}).output
    assert registration["state"] == "registered" and registration["package_id"] == definition.package_id
    assert registration["version"] == definition.version and registration["registration_id"].startswith("toolreg_")
    assert graph.tools.registered_candidate(definition.package_id) == candidate.name


@pytest.mark.parametrize(("identity", "summary", "body"), [
    ("../any", "Index", "A template directory"),
    (PLUGIN_ID, "Index\nallowed-tools: shell", "A template directory"),
    (PLUGIN_ID, "Index", " "),
    (PLUGIN_ID, "Index", "a" * (16 * 1024)),
    (PLUGIN_ID, "Index", "bad\x00data"),
])
def test_invalid_navigation_does_not_produce_a_candidate(identity, summary, body):
    with pytest.raises(ValueError):
        prepare_project_plugin_navigation(identity, summary=summary, navigation=body)


def test_private_native_project_registration_receipt_and_user_replacement(graph):
    from core.beichen_hub.sequence_protocol.project_navigation_owner import PACKET, ProjectNavigationOwner
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
    from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget

    access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
    owner = ProjectNavigationOwner(graph.tools, access)
    common = dict(plugin_id=PLUGIN_ID, owner_person_id="owner", workspace_id="ws", identity_epoch="e1",
                  worker_generation=1)

    def call(action, **kwargs):
        if action in {"register", "withdraw"}:
            kwargs.setdefault("commit_deadline_unix_ms", time_ns() // 1_000_000 + 3000)
        packet = PACKET.validate_python({**common, "action": action, **kwargs})
        return owner.dispatch(packet, nullcontext)

    op = dict(operation_id="a" * 64, previous=None)
    draft = dict(summary="Original navigation", navigation="Read the project index.")
    assert call("receipt", **op) == {"state": "unknown"}
    with pytest.raises(RuntimeError):
        call("register", **op, **draft, commit_deadline_unix_ms=1)
    assert call("receipt", **op) == {"state": "unknown"}
    original = call("register", **op, **draft)
    proof = original["registration"]
    assert call("archive_material", registration=proof) == draft
    with pytest.raises(ValueError):
        call("archive_material", registration=proof, workspace_id="other")
    assert proof["registration_revision"] == 1 and proof["operation_id"] == op["operation_id"]
    assert call("receipt", **op) == call("register", **op, **draft) == original
    with pytest.raises(ValueError):
        call("register", **op, **{**draft, "navigation": "Different input."})
    with pytest.raises(ValueError):
        call("receipt", **op, workspace_id="elsewhere")
    ready = {"state": "current", "revision": proof["registration_revision"]}
    assert call("current", registration=proof) == ready

    def toggle(target, enabled, field="workbench"):
        before = access.inspect(target)
        return access.set_flags(operation_id="settings-" + str(before.revision), actor_id="owner", caller="native_admin",
            target=target, expected_revision=before.revision, flags=before.flags.model_copy(update={field: enabled}),
            changed_field=field, authorize=lambda *_: True)["revision"]

    target = CallerAccessTarget(kind="skill", id=proof["skill"]["package_id"])
    assert not access.allows("workbench", target, "use")
    assert access.allows("beichen", target, "use")
    rev = toggle(target, True)
    assert call("current", registration=proof) == ready
    from core.shared.sequence_tool_groups import WORKBENCH_ENGINEERING_GROUP
    toggle(CallerAccessTarget(kind="tool_group", id=WORKBENCH_ENGINEERING_GROUP), False)
    toggle(target, False, "beichen")
    assert call("current", registration=proof) == ready
    toggle(target, False)
    assert not access.allows("workbench", target, "use") and not access.allows("beichen", target, "default_injection")
    assert access.allows("beichen", target, "use")  # Explicit invocation is independent of default injection.
    assert call("current", registration=proof) == ready
    assert toggle(target, True) > rev

    next_op = dict(operation_id="b" * 64, previous=proof)
    edited = call("register", **next_op, summary="Updated navigation", navigation="See new index.")["registration"]
    with pytest.raises(ValueError):
        call("archive_material", registration=proof)
    assert edited["registration_revision"] == 2 and edited["registration_id"] != proof["registration_id"]
    assert call("current", registration=proof)["reason"] == "skill_replaced_or_withdrawn"
    stale = dict(operation_id="c" * 64, previous=proof)
    assert call("register", **stale, **draft) == call("receipt", **stale) == {"state": "not_applied", "no_effect": stale}
    removed = dict(operation_id="e" * 64, previous=proof)
    assert call("withdraw", **removed) == call("receipt", **removed) == {
        "state": "original_absent", "absence": {"registration": proof, "observed_revision": 2,
                                               "operation_id": removed["operation_id"]}}
    assert call("current", registration=edited)["state"] == "current"
    last = dict(operation_id="d" * 64, previous=edited)
    withdrawn = call("withdraw", **last)
    assert withdrawn == call("receipt", **last) == call("withdraw", **last)
    assert withdrawn["withdrawal"]["withdrawn_revision"] == 3
    assert graph.tools.registered_candidate(target.id) is None


def test_project_navigation_cold_owner_preserves_exact_receipts_and_withdrawal(tmp_path):
    from core.beichen_hub.sequence_protocol.project_navigation_owner import PACKET, ProjectNavigationOwner
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess

    @contextmanager
    def opened(generation):
        with contextmanager(_graph_runtime)(tmp_path) as graph:
            access = SequenceResourcesAccess(graph.state, graph.tools, graph.protocols, graph.registry)
            owner = ProjectNavigationOwner(graph.tools, access)

            def call(action, **payload):
                scope = {"plugin_id": PLUGIN_ID, "owner_person_id": "fixture-owner", "workspace_id": "fixture-ws",
                         "identity_epoch": f"epoch-{generation}", "worker_generation": generation}
                if action in {"register", "withdraw"}:
                    payload.setdefault("commit_deadline_unix_ms", time_ns() // 1_000_000 + 3000)
                packet = PACKET.validate_python({**scope, "action": action, **payload})
                return owner.dispatch(packet, nullcontext)

            yield call, graph.tools

    first_op = {"operation_id": "1" * 64, "previous": None}
    first_draft = {"summary": "Original index", "navigation": "Read README.md before editing."}
    second_draft = {"summary": "New index", "navigation": "Read catalog.md before editing."}
    with opened(1) as (call, _):
        original = call("register", **first_op, **first_draft)
        first = original["registration"]
        assert first["registration_revision"] == 1

    with opened(2) as (call, _):
        assert call("receipt", **first_op) == original
        with pytest.raises(ValueError, match="original native project operation"):
            call("receipt", **first_op, workspace_id="another-workspace")
        assert call("current", registration=first) == {"state": "current", "revision": 1}
        assert call("archive_material", registration=first) == first_draft
        second_op = {"operation_id": "2" * 64, "previous": first}
        replacement = call("register", **second_op, **second_draft)
        second = replacement["registration"]
        assert second["registration_revision"] == 2 and second["registration_id"] != first["registration_id"]
        assert second["skill"]["package_id"] == first["skill"]["package_id"]

    with opened(3) as (call, tools):
        assert call("receipt", **second_op) == replacement
        assert call("archive_material", registration=second) == second_draft
        package = second["skill"]["package_id"]
        candidate = tools.registered_candidate(package)
        assert candidate is not None
        stale = {"operation_id": "3" * 64, "previous": first}
        rejected_stale = call("withdraw", **stale)
        assert rejected_stale["state"] == "original_absent"
        assert rejected_stale["absence"]["observed_revision"] == 2
        assert tools.registered_candidate(package) == candidate
        exact = {"operation_id": "4" * 64, "previous": second}
        withdrawn = call("withdraw", **exact)
        assert withdrawn["state"] == "withdrawn" and withdrawn["withdrawal"]["withdrawn_revision"] == 3

    with opened(4) as (call, tools):
        assert call("receipt", **stale) == rejected_stale
        assert call("receipt", **exact) == call("withdraw", **exact) == withdrawn
        assert call("current", registration=second) == {"state": "not_current", "reason": "skill_replaced_or_withdrawn"}
        with pytest.raises(ValueError, match="Skill changed"):
            call("archive_material", registration=second)
        assert tools.registered_candidate(package) is None
