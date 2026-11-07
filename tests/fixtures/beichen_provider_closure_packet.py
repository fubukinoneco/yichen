"""Synthetic B01/B02/B04-B06 packet; no runtime or provider is started here."""
from __future__ import annotations

import json
import re
import zipfile
from dataclasses import asdict
from pathlib import Path
from uuid import uuid4

from tests.fixtures.beichen_bounded_provider_runtime import FixtureError, Limits

CHECKPOINT = "author_package_business"
NATIVE_FILTER = (
    "beichen_provider_closure_app_fixture::"
    "real_native_author_package_attachment_and_business_owner"
)
LIMITS = Limits(
    calls=18, calls_per_run=9, runs=2, output_per_call=2000,
    output_total=36000, input_bytes_per_call=180000,
    input_bytes_total=1800000, run_seconds=480, batch_seconds=1080,
)
TOOLS = (
    "beichen_sequence_create_protocol", "beichen_sequence_validate_protocol",
    "beichen_sequence_register_protocol", "beichen_sequence_list_protocols",
    "beichen_sequence_run_protocol", "beichen_sequence_create_package",
    "beichen_sequence_export_package", "beichen_sequence_import_package",
    "beichen_sequence_inspect_package", "xingshi_query", "xingshi_mutate_business",
)
FOUNDATION = ("beichen_list_capabilities", "beichen_explore_package", "beichen_describe_capability")
PRODUCER_TOOLS = TOOLS[:7]
CONSUMER_TOOLS = TOOLS[6:]


def _encoded(value):
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")).encode("utf-8")


def specimens(marker: str):
    if re.fullmatch(r"closure_[0-9a-f]{24}", marker) is None:
        raise FixtureError("fixture.closure_marker_invalid")
    ordinary = {
        "protocol_id": f"synthetic.{marker}.ordinary", "protocol_name": "Synthetic closure ordinary",
        "version": "1.0.0", "description": "Owned original-tool composition; no user material.",
        "entry_node": "list", "nodes": [
            {"node_id": "list", "node_type": "tool", "title": "List protocols",
             "interface_ref": {"kind": "tool", "ref_id": "beichen.sequence.list_protocols"}},
            {"node_id": "done", "node_type": "output", "title": "Done", "instruction": "SYNTHETIC_CLOSURE_EXECUTED"},
        ], "bindings": [{"from_node": "list", "to_node": "done"}],
    }
    child = {
        "protocol_id": f"synthetic.{marker}.material", "protocol_name": "Synthetic passive material",
        "version": "1.0.0", "description": "Never execute, register, load scripts, or connect MCP.",
        "entry_node": "script", "nodes": [
            {"node_id": "script", "node_type": "script", "title": "Script", "interface_ref": {"kind": "script", "ref_id": "synthetic.closure.script"}},
            {"node_id": "choice", "node_type": "condition", "title": "Choice"},
            {"node_id": "mcp", "node_type": "mcp", "title": "MCP", "interface_ref": {"kind": "mcp", "ref_id": "synthetic.closure.mcp"}},
            {"node_id": "skill", "node_type": "skill", "title": "Skill", "interface_ref": {"kind": "skill", "ref_id": "synthetic.closure.skill"}},
            {"node_id": "done", "node_type": "output", "title": "Done"},
        ], "bindings": [
            {"from_node": "script", "to_node": "choice"},
            {"from_node": "choice", "to_node": "mcp", "label": "remote"},
            {"from_node": "choice", "to_node": "skill", "is_default": True},
            {"from_node": "mcp", "to_node": "skill"}, {"from_node": "skill", "to_node": "done"},
        ],
    }
    passive = {
        "protocol_id": f"synthetic.{marker}.passive", "protocol_name": "Synthetic complete passive closure",
        "version": "1.0.0", "description": "Two explicit references share one complete passive child.",
        "entry_node": "first", "nodes": [
            {"node_id": "first", "node_type": "protocol", "title": "First"},
            {"node_id": "second", "node_type": "protocol", "title": "Second"},
            {"node_id": "done", "node_type": "output", "title": "Done"},
        ], "bindings": [{"from_node": "first", "to_node": "second"}, {"from_node": "second", "to_node": "done"}],
    }
    files = {
        "materials/protocol/child.json": _encoded(child),
        "materials/script/main.py": b"from .deps import helper\nraise RuntimeError('passive only')\r\n",
        "materials/script/deps/helper.py": b"VALUE = 7\n",
        "materials/mcp/definition.json": b'{"transport":"https","url":"https://closure.invalid","name":"synthetic"}\n',
        "materials/skill/SKILL.md": b"# Synthetic\n[Reference](references/nested.md)\n",
        "materials/skill/references/nested.md": b"See ../skills/sub/SKILL.md\n",
        "materials/skill/skills/sub/SKILL.md": b"# Complete nested skill\n",
        "materials/skill/skills/sub/scripts/helper.py": b"VALUE = 8\r\n",
        "materials/skill/templates/template.txt": b"synthetic template\n",
        "materials/skill/assets/picture.png": b"\x89PNG\r\n\x1a\nsynthetic-passive-image\0",
        "materials/skill/bin/owned-helper.exe": b"MZ\0synthetic-passive-owned-bytes\xff",
    }
    references = [
        {"kind": "script", "ref_id": "synthetic.closure.script", "paths": [name for name in files if name.startswith("materials/script/")]},
        {"kind": "mcp", "ref_id": "synthetic.closure.mcp", "paths": ["materials/mcp/definition.json"],
         "requirements": [{"requirement_id": "closure_mcp_service", "kind": "external_service", "reason": "Destination must separately install and authorize its MCP service; never connect on import."}]},
        {"kind": "skill", "ref_id": "synthetic.closure.skill", "paths": [name for name in files if name.startswith("materials/skill/")]},
    ]
    package = {
        "definition": passive, "references": references, "required_paths": list(files),
        "nested_protocols": [{"node_id": node, "child_protocol_id": child["protocol_id"], "definition_path": "materials/protocol/child.json"} for node in ("first", "second")],
        "requirements": [{"requirement_id": "closure_owner_runtime", "kind": "owner_runtime", "reason": "Passive data is not installed or executable. PROTOCOL has no execution owner; destination runtimes and credentials are not carried."}],
    }
    return ordinary, package, files


def prepare_packet(owned_root: Path, source_config: Path, channel_id: str, model_id: str, *, live=False):
    root = owned_root.resolve()
    if not root.is_dir() or any(root.iterdir()):
        raise FixtureError("fixture.closure_root_must_be_empty")
    marker = "closure_" + uuid4().hex[:24]
    ordinary, package, files = specimens(marker)
    material = root / "synthetic-materials.zip"
    with zipfile.ZipFile(material, "w", compression=zipfile.ZIP_STORED) as archive:
        for name, content in sorted(files.items()):
            info = zipfile.ZipInfo(name.removeprefix("materials/"), date_time=(1980, 1, 1, 0, 0, 0))
            archive.writestr(info, content)
    packet = {
        "schema_version": 1, "checkpoint": CHECKPOINT, "mode": "live" if live else "fake",
        "owned_root": str(root), "source_config": str(source_config.resolve()),
        "channel_id": channel_id, "model_id": model_id, "limits": asdict(LIMITS),
        "marker": marker, "ordinary": ordinary, "package": package,
        "requests": {phase: f"{marker}-{phase}" for phase in ("producer", "consumer")},
        "session_id": f"{marker}-session", "material_filename": material.name,
        "native_filter": NATIVE_FILTER, "execution": "pending_separate_native_and_provider_approval",
        "scope": "original_native_synthetic_owner_not_installed_release_or_visual_ui",
    }
    (root / "closure-packet.json").write_bytes(_encoded(packet))
    return packet


def load_packet(path: Path):
    packet = json.loads(path.read_bytes())
    if (packet.get("schema_version") != 1 or packet.get("checkpoint") != CHECKPOINT
            or packet.get("mode") not in {"fake", "live"} or packet.get("limits") != asdict(LIMITS)
            or packet.get("native_filter") != NATIVE_FILTER
            or packet.get("material_filename") != "synthetic-materials.zip"
            or packet.get("execution") != "pending_separate_native_and_provider_approval"
            or packet.get("scope") != "original_native_synthetic_owner_not_installed_release_or_visual_ui"):
        raise FixtureError("fixture.closure_packet_invalid")
    root = Path(packet["owned_root"]).resolve()
    if path.name != "closure-packet.json" or not path.parent.samefile(root):
        raise FixtureError("fixture.closure_packet_root_mismatch")
    ordinary, package, _ = specimens(packet["marker"])
    if packet["ordinary"] != ordinary or packet["package"] != package:
        raise FixtureError("fixture.closure_specimen_changed")
    expected = {phase: f"{packet['marker']}-{phase}" for phase in ("producer", "consumer")}
    if packet["requests"] != expected or packet["session_id"] != f"{packet['marker']}-session":
        raise FixtureError("fixture.closure_request_scope_changed")
    return packet


def producer_prompt(packet, attachment_id):
    package = {**packet["package"], "materials": [{"attachment_id": attachment_id, "destination": "materials", "format": "zip_tree"}]}
    return (
        f"CLOSURE_PHASE=producer\nSynthetic source marker: {packet['marker']}\n"
        "Use ordinary progressive list/explore and D2 descriptions, not hidden IDs or paths. "
        "Create the exact ordinary protocol below, validate its returned candidate, register it, "
        "describe the registered protocol for D3 and run it once. Its TOOL must use the original "
        "beichen_sequence_list_protocols owner. Also create the exact complete passive package "
        "from the current attached ZIP and export that returned candidate as one attachment. "
        "Do not register/run the passive graph, execute scripts/binaries, connect MCP, change "
        "settings/permissions, migrate/formally write memories, or touch other data. Stop on a "
        "missing capability/confirmation/failure; no retry, route change or replacement operation. "
        "Batch independent discovery/descriptions where supported. Finish only after the original "
        "tools returned, with SYNTHETIC_CLOSURE_PRODUCER_DONE.\n"
        + "CLOSURE_ARGUMENTS_JSON_BEGIN\n"
        + json.dumps({"ordinary_definition": packet["ordinary"], "package_arguments": package}, ensure_ascii=True, separators=(",", ":"))
        + "\nCLOSURE_ARGUMENTS_JSON_END\n"
    )


def consumer_prompt(packet, attachment_id):
    return (
        f"CLOSURE_PHASE=consumer\nSynthetic source marker: {packet['marker']}\n"
        f"Current original exported package attachment ID: {attachment_id}. "
        "Use ordinary progressive disclosure and D2. Import this exact current attachment into "
        "a passive candidate, inspect it and re-export it; never register/run the passive graph. "
        "Separately query xingshi_query dataset=formal_memory for the synthetic source marker; "
        "use a real source ID returned by that query, never invent source_refs. Create exactly one "
        "temporary_knowledge record with concrete synthetic reason/source and content '<marker> "
        "revision one'. Query its actual record_id and modified_at. Update only that record's content "
        "to '<marker> revision two' using the exact queried modified_at. Then make exactly one "
        "intentional stale-CAS update with the pre-update modified_at and content '<marker> revision "
        "rejected'. It must return nonretryable xingshi.business.state_changed; treat this expected "
        "conflict as evidence, do not retry. Query the same record again and verify revision two "
        "remains. No formal-memory writes, migrations, permissions, account changes, deletions, "
        "shell/script/binary execution or MCP connections. Stop for any other failure or required "
        "confirmation. Finish with SYNTHETIC_CLOSURE_CONSUMER_DONE; your final claim is not proof."
    )


class ClosureScopePolicy:
    """An extra fixture deny fence; original native decisions are never widened."""
    def __init__(self, original, packet):
        self.original, self.packet = original, packet

    def evaluate(self, request, definition, context):
        from core.beichen_hub.contracts import CapabilityPolicyDecision, CapabilityPolicyOutcome
        decision = self.original.evaluate(request, definition, context)
        if decision.outcome != CapabilityPolicyOutcome.ALLOW:
            return decision
        if self._allowed(request.llm_name, request.arguments):
            return decision
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY,
                                        code="fixture.closure_scope_refused", message="Outside the synthetic closure scope.")

    def _allowed(self, name, arguments):
        if name in FOUNDATION:
            return True
        if name not in TOOLS:
            return False
        if name == "beichen_sequence_create_protocol":
            return arguments.get("definition") == self.packet["ordinary"]
        if name == "beichen_sequence_create_package":
            return all(arguments.get(key) == value for key, value in self.packet["package"].items())
        if name == "beichen_sequence_run_protocol":
            return arguments.get("protocol_id") == self.packet["ordinary"]["protocol_id"]
        if name == "beichen_sequence_export_package":
            return arguments.get("kind") == "candidate"
        if name == "xingshi_query":
            return (arguments.get("dataset") in {"formal_memory", "temporary_knowledge"}
                    and arguments.get("query_text") == self.packet["marker"])
        if name == "xingshi_mutate_business":
            return (arguments.get("dataset") == "temporary_knowledge"
                    and arguments.get("action") in {"create", "update"}
                    and arguments.get("payload") in [{"content": f"{self.packet['marker']} revision {suffix}"} for suffix in ("one", "two", "rejected")])
        return True


def tool_output(body, call_id):
    for message in reversed(body.get("messages", [])):
        if message.get("role") != "tool" or message.get("tool_call_id") != call_id:
            continue
        content = message.get("content")
        if not isinstance(content, str):
            raise FixtureError("fixture.closure_tool_message_invalid")
        value = json.loads(content)
        if isinstance(value, dict) and isinstance(value.get("result"), dict):
            return value["result"].get("output")
        if isinstance(value, dict) and "output" in value:
            return value["output"]
        raise FixtureError("fixture.closure_tool_evidence_unavailable")
    raise FixtureError("fixture.closure_tool_result_missing")


class DeterministicClosureModel:
    """Only a model substitute; all host effects and disclosure remain original."""
    def __init__(self, packet):
        self.packet = packet
        self.steps = {"producer": 0, "consumer": 0}

    def response(self, body):
        import httpx
        latest = next((item.get("content", "") for item in reversed(body["messages"]) if item.get("role") == "user"), "")
        phase = "producer" if "CLOSURE_PHASE=producer" in latest else "consumer" if "CLOSURE_PHASE=consumer" in latest else None
        if phase is None:
            raise FixtureError("fixture.closure_model_phase_missing")
        step = self.steps[phase]
        self.steps[phase] += 1
        calls = self._calls(phase, step, body, latest)
        available = {tool["function"]["name"] for tool in body.get("tools", [])}
        if any(name not in available for _, name, _ in calls):
            raise FixtureError("fixture.closure_tool_not_disclosed")
        message = {"role": "assistant", "content": None if calls else f"SYNTHETIC_CLOSURE_{phase.upper()}_DONE"}
        if calls:
            message["tool_calls"] = [{"id": identifier, "type": "function", "function": {"name": name, "arguments": json.dumps(arguments, ensure_ascii=True)}} for identifier, name, arguments in calls]
        return httpx.Response(200, json={"id": f"closure-{phase}-{step}", "choices": [{"message": message, "finish_reason": "tool_calls" if calls else "stop"}], "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}})

    def _calls(self, phase, step, body, latest):
        if step == 0:
            calls = [(f"{phase}-discovery", "beichen_list_capabilities", {"query": "sequence"})]
            if phase == "consumer":
                calls.append(("consumer-business-discovery", "beichen_list_capabilities", {"query": "xingshi"}))
            return calls
        if step == 1:
            return [(f"{phase}-describe-{index}", "beichen_describe_capability", {"name": name}) for index, name in enumerate(PRODUCER_TOOLS if phase == "producer" else CONSUMER_TOOLS)]
        if phase == "producer":
            if step == 2:
                supplied = json.loads(latest.split("CLOSURE_ARGUMENTS_JSON_BEGIN\n", 1)[1].split("\nCLOSURE_ARGUMENTS_JSON_END", 1)[0])
                return [("author-create", TOOLS[0], {"definition": supplied["ordinary_definition"]}), ("package-create", TOOLS[5], supplied["package_arguments"])]
            if step == 3:
                return [("author-validate", TOOLS[1], {"candidate_id": tool_output(body, "author-create")["candidate_id"]}), ("package-export", TOOLS[6], {"kind": "candidate", "id": tool_output(body, "package-create")["candidate_id"]})]
            if step == 4:
                return [("author-register", TOOLS[2], {"candidate_id": tool_output(body, "author-create")["candidate_id"]})]
            if step == 5:
                return [("author-describe", "beichen_describe_capability", {"name": self.packet["ordinary"]["protocol_id"], "target_kind": "ability_protocol"})]
            if step == 6:
                return [("author-run", TOOLS[4], {"protocol_id": self.packet["ordinary"]["protocol_id"]})]
            if step == 7:
                return []
        else:
            query = {"dataset": "temporary_knowledge", "query_text": self.packet["marker"], "limit": 5, "offset": 0}
            if step == 2:
                attachment_id = re.search(r"attachment ID: ([^. ]+)\.", latest).group(1)
                return [("package-import", TOOLS[7], {"attachment_id": attachment_id}), ("source-query", "xingshi_query", {**query, "dataset": "formal_memory"})]
            if step == 3:
                records = tool_output(body, "source-query")["records"]
                if not records:
                    raise FixtureError("fixture.closure_source_not_visible")
                source = next((records[0].get(key) for key in ("memory_id", "record_id", "source_id") if records[0].get(key)), None)
                if source is None:
                    raise FixtureError("fixture.closure_original_source_missing")
                target = tool_output(body, "package-import")["candidate_id"]
                return [("package-inspect", TOOLS[8], {"candidate_id": target}), ("package-reexport", TOOLS[6], {"kind": "candidate", "id": target}),
                        ("knowledge-create", "xingshi_mutate_business", {"dataset": "temporary_knowledge", "action": "create", "reason": "Synthetic original owner closure", "source_refs": [source], "payload": {"content": f"{self.packet['marker']} revision one"}})]
            if step in {4, 7}:
                return [("knowledge-query" if step == 4 else "knowledge-readback", "xingshi_query", query)]
            if step in {5, 6}:
                created = tool_output(body, "knowledge-create")
                current = next(row for row in tool_output(body, "knowledge-query")["records"] if row["record_id"] == created["record_id"])
                source = tool_output(body, "source-query")["records"][0]
                source_id = next(source[key] for key in ("memory_id", "record_id", "source_id") if source.get(key))
                return [("knowledge-update" if step == 5 else "knowledge-stale", "xingshi_mutate_business",
                         {"dataset": "temporary_knowledge", "action": "update", "record_id": created["record_id"], "expected_modified_at": current["modified_at"], "reason": "Synthetic current update" if step == 5 else "Intentional stale CAS contract", "source_refs": [source_id], "payload": {"content": f"{self.packet['marker']} revision {'two' if step == 5 else 'rejected'}"}})]
            if step == 8:
                return []
        raise FixtureError("fixture.closure_model_step_exceeded")
