"""Interactive reads against the original Sequence owner and actual request assembly."""

from hashlib import sha256
import json
from threading import Event
from types import SimpleNamespace
from uuid import uuid4

import pytest

from core.beichen_hub.capabilities.disclosure_directory import CapabilityDisclosureDirectory
from core.beichen_hub.capabilities.tool_package_contracts import ToolBindingKind
from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget
from core.beichen_hub.sequence_protocol.interfaces import ProtocolInterfaceRegistry
from core.beichen_hub.sequence_protocol.monitoring_owner import SequenceProtocolMonitor
from core.beichen_hub.sequence_protocol.note_organizing import note_organizing_protocol_provider
from core.beichen_hub.sequence_protocol.official_skills import read_official_skill
from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
from core.beichen_hub.sequence_protocol.shared_skill_materials import SharedSkillMaterials
from core.beichen_hub.sequence_protocol.standard_skill_package import read_owned_standard_skill
from core.conversation_framework.agents import AGENT_DESCRIPTOR_REF
from core.shared.note_skill_contract import NOTE_SKILL_ID
from core.shared.sequence_skill_wire import SKILL_BODY_MAX_BYTES, SKILL_MATERIAL_DESCRIPTOR_REF, SKILL_OPERATION, SKILL_ROUTE
from core.yichen_llm_workbench.v2.agent_runtime.codec import tool_function_name
from tests.beichen_hub.test_sequence_monitoring_owner import start as start_monitor, stop as stop_monitor
from tests.beichen_hub.test_standard_skill_integration import _import, _skill_files, graph  # noqa: F401
from tests.conversation_framework.test_local_history import conversation  # noqa: F401
from tests.conversation_framework.test_note_page_channel import _call_note, _call_tool, _response, _vendor_fixture, workbench_notes  # noqa: F401


_READ_NAME = tool_function_name(SKILL_MATERIAL_DESCRIPTOR_REF)
_PAINTING_TAIL = "Painting-guide final bound marker 039f."
_RESOURCE_TEXT = "Use the known result 42.\n[redacted-authorization]\n"
_SYNTHETIC_TOKEN = "synthetic-resource-fixture-marker"


@pytest.fixture
def skill_catalog(graph, tmp_path):
    provider = note_organizing_protocol_provider()
    protocol, = provider.load()
    _, note_material = read_official_skill(protocol)
    long_painting = "".join(f"{index:04d}: Draw a clear edge; retain warm shadows and adjust the brush. \u6c34\u5f69.\n"
                            for index in range(820)) + _PAINTING_TAIL
    def painting_files(body):
        files = {path.replace("foreign-demo", "external-painting"): value.replace(b"foreign-demo", b"external-painting")
                 for path, value in _skill_files(body=body, flow=True).items()}
        files["external-painting/references/rule.md"] += f"Authorization: Bearer {_SYNTHETIC_TOKEN}\n".encode()
        return files

    painting = _import(graph, painting_files(long_painting))
    registered = graph.call("beichen_tools_register_package", {"candidate_id": painting["candidate_id"]}).output
    assert registered["catalog_loaded"]
    protocols = AbilityProtocolRegistry(providers=(provider,))
    protocols.start()
    interfaces = ProtocolInterfaceRegistry()
    interfaces.start()
    monitor = SequenceProtocolMonitor(tmp_path / "direct-skill-monitor.db")
    start_monitor(monitor)
    access = SequenceResourcesAccess(graph.state, graph.tools, protocols, graph.registry)
    owner = SharedSkillMaterials(SimpleNamespace(tool_package_author=graph.tools, sequence_resources_access=access,
        managed_skill_owner=SimpleNamespace(runtime=SimpleNamespace(monitoring=monitor)), persona_store=graph.persona,
        capability_registry=graph.registry, sequence_protocols=protocols, sequence_interfaces=interfaces,
        tool_disclosure_directory=CapabilityDisclosureDirectory(graph.state.capability_directory),
        managed_mcp_owner=graph.tools.binding_resolver.mcp_owner, runtime_state=graph.state))

    def visibility(enabled):
        target = CallerAccessTarget(kind="skill", id=painting["package_id"])
        access.set_flags(operation_id=uuid4().hex, actor_id="owner", caller="native_admin", target=target,
            flags={"beichen": True, "workbench": enabled}, expected_revision=access.inspect(target).revision,
            authorize=lambda *_: True)

    def change_owner(kind):
        if kind == "withdrawn":
            visibility(False)
        elif kind == "replaced":
            new = _import(graph, painting_files("Revised painting guide; never disclosed in the old turn."))
            assert new["package_id"] == painting["package_id"] and new["version"] != painting["version"]
            result = graph.call("beichen_tools_register_package", {"candidate_id": new["candidate_id"],
                "expected_revision": registered["revision"]}).output
            assert result["revision"] == registered["revision"] + 1
        else:
            assert kind == "unregistered"
            graph.call("beichen_tools_unregister_package", {"package_id": painting["package_id"],
                                                             "expected_revision": registered["revision"]})
            assert graph.tools.registered_candidate(painting["package_id"]) is None

    def run(kind, **fields):
        return owner.handle("skill_" + kind, fields, Event())

    scope = {"owner_person_id": "person-id", "subject_id": "local-user", "workspace_id": "history-workspace",
             "identity_epoch": "1", "project_id": "a" * 32, "conversation_id": "b" * 32, "owner_epoch": 0,
             "workbench_worker": "direct-fixture:1"}
    try:
        visibility(True)
        offers = {row["pin"]["package_id"]: row for row in run("offer", scope=scope)["offers"]}
        painting_offer = offers[painting["package_id"]]
        original = graph.tools.read_current_owned_head(painting["package_id"], ToolBindingKind.SKILL)
        body = read_owned_standard_skill(original.definition, original.materials).body
        assert 56 * 1024 < len(body.encode("utf-8")) <= SKILL_BODY_MAX_BYTES
        yield SimpleNamespace(run=run, change_owner=change_owner, note=offers[NOTE_SKILL_ID], note_body=note_material.body,
                              painting=painting_offer, painting_body=body)
    finally:
        owner.close()
        stop_monitor(monitor)
        interfaces.stop()
        protocols.stop()


def _connect(c, monkeypatch, catalog, *, after=None):
    gateway = c.runtime._host_gateway
    original = gateway.request
    calls = []

    def request(**kwargs):
        if kwargs["operation"] != SKILL_OPERATION:
            return original(**kwargs)
        assert kwargs["parent_request_id"] == SKILL_ROUTE
        fields = kwargs["payload"].copy()
        kind = fields.pop("kind")
        fields["scope"] = {**fields["scope"], "workbench_worker": "direct-fixture:1"}
        result = catalog.run(kind, **fields)
        calls.append((kind, fields, result["state"]))
        if after is not None:
            after(kind)
        return result

    monkeypatch.setattr(gateway, "request", request)
    return calls


def _function_names(wire):
    return {item["function"]["name"] for item in wire.get("tools", [])}


def _open(wire, skill_ref, **arguments):
    return _call_tool(wire, SKILL_MATERIAL_DESCRIPTOR_REF, {"skill_ref": skill_ref, **arguments})


def _last_result(wire):
    return json.loads(next(row["content"] for row in reversed(wire["messages"]) if row["role"] == "tool"))


def _received_body(wire, body, *, expected):
    contents = [row["content"] for row in wire["messages"] if isinstance(row.get("content"), str)]
    assert sum(text.count(body) for text in contents) == expected


def _answer(_wire):
    return _response({"content": "Isolated request evidence verified."}, "stop")


def test_main_reads_exact_official_and_imported_guides_once_and_keeps_note_tool(workbench_notes, monkeypatch, skill_catalog):
    c, scope, _, failures = workbench_notes
    stock, imported = skill_catalog.note, skill_catalog.painting
    note_ref, painting_ref = stock["pin"]["content_pin"], imported["pin"]["content_pin"]
    note_body, painting_body = skill_catalog.note_body, skill_catalog.painting_body
    calls = _connect(c, monkeypatch, skill_catalog)
    filename, data, _ = _vendor_fixture("samsung")
    attachment = c.add(scope, filename, data)
    declarations = []

    def initial(wire):
        assert c.runtime._host._assembly.composition.settings_store.load().allowed_child_model_refs == ()
        from core.shared.conversation_expression import EXPRESSION_GUIDE, EXPRESSION_HINT
        assert EXPRESSION_HINT in wire["messages"][0]["content"]
        assert EXPRESSION_GUIDE not in wire["messages"][0]["content"]
        declarations.append(wire["tools"])
        assert _READ_NAME in _function_names(wire)
        assert note_ref in json.dumps(wire) and painting_ref in json.dumps(wire)
        _received_body(wire, note_body, expected=0)
        assert _PAINTING_TAIL not in json.dumps(wire)
        return _open(wire, "0" * 64)

    def try_page_first(wire):
        assert _last_result(wire)["executed"] is False
        return _open(wire, painting_ref, path="references/rule.md")

    def read_note(wire):
        rejected = _last_result(wire)
        assert rejected["executed"] is False and rejected["error"]["code"] == "llm.workbench.sequence_skill_not_activated"
        return _open(wire, note_ref)

    def validate_receipt(wire, offer, body, *, status="material_read"):
        result = _last_result(wire)
        assert result["outcome_known"] and result["executed"] and result["effect"] is False
        material = result["result"]
        assert material == {"status": status, "skill_ref": offer["pin"]["content_pin"],
            "version": offer["pin"]["version"], "revision": offer["revision"],
            "material_sha256": sha256(body.encode()).hexdigest(), "material_bytes": len(body.encode())}
        _received_body(wire, body, expected=1)
        assert wire["tools"] == declarations[0]
        if status == "material_read":
            call, paired_result, scoped_material = wire["messages"][-3:]
            assert call["tool_calls"][0]["id"] == paired_result["tool_call_id"]
            assert scoped_material["role"] == "user" and scoped_material["content"].endswith(body)

    def inspect_note(wire):
        validate_receipt(wire, stock, note_body)
        return _call_note(wire, "inspect", {"source": {"attachment_id": attachment}})

    def read_painting(wire):
        assert _last_result(wire)["executed"] is True, failures
        assert _PAINTING_TAIL not in json.dumps(wire)
        return _open(wire, painting_ref)

    def repeat_painting(wire):
        validate_receipt(wire, imported, painting_body)
        return _open(wire, painting_ref)

    def deny_graph(wire):
        validate_receipt(wire, imported, painting_body, status="material_already_read")
        _received_body(wire, note_body, expected=1)
        return _open(wire, painting_ref, path="flow.json")

    def read_reference(wire):
        assert _last_result(wire)["executed"] is False
        return _open(wire, painting_ref, path="references/rule.md")

    def verify_reference(wire):
        result = _last_result(wire)["result"]
        assert result["status"] == "resource_read" and result["resource"]["text"] == _RESOURCE_TEXT
        assert result["resource"]["version"] == imported["pin"]["version"]
        assert _SYNTHETIC_TOKEN not in json.dumps(wire)
        assert wire["tools"] == declarations[0]
        return _open(wire, painting_ref, path="references/rule.md", start_line=1)

    def repeat_reference(wire):
        result = _last_result(wire)["result"]
        assert result["status"] == "resource_already_read" and "resource" not in result
        assert len([row for row in wire["messages"] if row["role"] == "tool"
                    and (json.loads(row["content"]).get("result") or {}).get("status") == "resource_read"]) == 1
        return _answer(wire)

    c.scripts.extend((initial, try_page_first, read_note, inspect_note, read_painting, repeat_painting, deny_graph,
                      read_reference, verify_reference, repeat_reference))
    turn_id = c.start(scope, "Read the offered guides and inspect this Samsung attachment.", [attachment])
    terminal, _ = c.events(scope, turn_id, "turn.state", timeout_seconds=75)
    assert terminal["state"] == "completed", (terminal, failures)
    assert [(fields["pin"], fields["child_execution_id"]) for kind, fields, state in calls
            if kind == "activate" and state == "available"] == [(offer["pin"], "interactive-" + turn_id)
                                                               for offer in (stock, imported)]
    assert [(fields["path"], state) for kind, fields, state in calls if kind == "read"] == [
        ("flow.json", "unavailable"), ("references/rule.md", "available")]

    def cold_followup(wire):
        _received_body(wire, note_body, expected=0)
        assert _PAINTING_TAIL not in json.dumps(wire) and "Use the known result 42." not in json.dumps(wire)
        assert "private_skill_material_not_retained" in json.dumps(wire)
        return _answer(wire)

    c.scripts.append(cold_followup)
    new_turn = c.start(scope, "Continue without reopening any guide.")
    assert c.events(scope, new_turn, "turn.state")[0]["state"] == "completed"
    assert sum(kind == "activate" for kind, _, _ in calls) == 2


@pytest.mark.parametrize("child_scope", ["direct", "limited", "preselected"])
def test_child_uses_its_own_direct_read_grant_or_respects_an_explicit_subset(conversation, monkeypatch, skill_catalog,
                                                                          child_scope):
    c = conversation
    scope, _ = c.session("Parent and child Skill scope", mode="full")
    calls = _connect(c, monkeypatch, skill_catalog)
    settings = c.runtime._host._assembly.composition.settings_store.load()
    reply = c.runtime._control_port.call({"schema_version": "2.0", "operation": "llm.control.apply",
        "expected_settings_revision": settings.revision, "caller_idempotency_key": "direct-skill-child-fixture",
        "patch": {"allowed_child_model_refs": [settings.default_main_model_ref], "child_slots_per_main": 2}})
    assert reply.error is None
    skill_ref = skill_catalog.note["pin"]["content_pin"]
    note_body = skill_catalog.note_body
    child_prompt = "Complete your own guide check."
    limited, preselected = child_scope == "limited", child_scope == "preselected"

    def launch(wire):
        _received_body(wire, note_body, expected=1)
        return _call_tool(wire, AGENT_DESCRIPTOR_REF, {"action": "spawn", "text": child_prompt,
            **({"tool_refs": []} if limited else {}), **({"skill_ref": skill_ref} if preselected else {})})

    parent_wires = [lambda wire: _open(wire, skill_ref), launch]
    child_wires = []

    def classify(wire):
        if any(row["role"] == "user" and row.get("content") == child_prompt for row in wire["messages"]):
            child_wires.append(wire)
            if len(child_wires) == 1:
                _received_body(wire, note_body, expected=int(preselected))
                assert (_READ_NAME in _function_names(wire)) is not limited
                assert (skill_ref in json.dumps(wire)) is not limited
                return _answer(wire) if limited else _open(wire, skill_ref)
            _received_body(wire, note_body, expected=1)
            assert _last_result(wire)["result"]["status"] == ("material_already_read" if preselected else "material_read")
            return _answer(wire)
        if parent_wires:
            return parent_wires.pop(0)(wire)
        _received_body(wire, note_body, expected=1)
        return _answer(wire)

    c.scripts.extend([classify] * 7)  # Parent and child wire steps may interleave.
    turn_id = c.start(scope, "Open your guide and optionally delegate a separate check.")
    terminal, _ = c.events(scope, turn_id, "turn.state")
    assert terminal["state"] == "completed"
    assert len(child_wires) == (1 if limited else 2)
    activations = [fields for kind, fields, state in calls if kind == "activate" and state == "available"]
    assert len(activations) == len({fields["child_execution_id"] for fields in activations}) == (1 if limited else 2)
    assert activations[0]["child_execution_id"] == "interactive-" + turn_id
    assert all(fields["scope"]["conversation_id"] == scope["conversation_id"] for fields in activations)


@pytest.mark.parametrize("owner_change", ["withdrawn", "replaced", "unregistered"])
def test_owner_change_between_activation_and_model_send_blocks_the_body(conversation, monkeypatch, skill_catalog,
                                                                        owner_change):
    c = conversation
    scope, _ = c.session("Withdraw the exact Skill", mode="full")
    skill_ref = skill_catalog.painting["pin"]["content_pin"]

    def change(kind):
        if kind == "activate":
            skill_catalog.change_owner(owner_change)

    calls = _connect(c, monkeypatch, skill_catalog, after=change)
    c.scripts.append(lambda wire: _open(wire, skill_ref))
    turn_id = c.start(scope, "Read the painting guide from the current catalog.")
    terminal, _ = c.events(scope, turn_id, "turn.state")
    assert terminal["state"] == "failed" and terminal["code"] == "llm.interactive.sequence_skill_unavailable"
    assert terminal["sequence_failure_source"] == "skill_pin"
    assert len(c.wires) == 1 and _PAINTING_TAIL not in json.dumps(c.wires[0])
    assert [(kind, state) for kind, _, state in calls if kind in {"activate", "check", "read"}] == [
        ("activate", "available"), ("check", "unavailable")]
