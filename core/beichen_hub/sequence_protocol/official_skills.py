"""Release-owned standard package views of unchanged registered graphs."""
from __future__ import annotations

from pathlib import Path

from core.shared.note_skill_contract import NOTE_SKILL_ID
from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GUIDE_ID

from ..contracts import AbilityProtocol, sequence_canonical_hash
from .guidance import WORKBENCH_USE_PURPOSE
from .package_archive import read_owned_file
from .standard_skill import StandardSkill, read_standard_skill


ROOT = Path(__file__).resolve().parent / "official_skills"
_NAMES = {
    "beichen.data_chart.design": "data-chart-design",
    "beichen.media.reading": "media-reading",
    NOTE_SKILL_ID: "note-organizing",
    "beichen.sequence.authoring_guide": "sequence-authoring",
    "beichen.hub.operating_guide": "beichen-operating",
    "yichen.framework.operating_guide": "yichen-operating",
    WORKBENCH_CONTROL_GUIDE_ID: "workbench-use",
}
_FILES = ("SKILL.md", "flow.json")


def display_graph(protocol: AbilityProtocol) -> dict:
    return {"status": "available", "display_only": True, "schema_version": 1,
            "entry_node": protocol.entry_node,
            "nodes": [{"id": node.node_id, "type": node.node_type.value, "title": node.title}
                      for node in protocol.nodes],
            "edges": [{"from": edge.from_node, "to": edge.to_node, **({"label": edge.label} if edge.label else {})}
                      for edge in protocol.bindings]}


def read_official_skill(protocol: AbilityProtocol) -> tuple[str, StandardSkill] | None:
    name = _NAMES.get(protocol.protocol_id)
    if name is None:
        return None
    files = {leaf: read_owned_file(ROOT / name / leaf) for leaf in _FILES}
    skill = read_standard_skill(files, directory_name=name)
    meta = skill.metadata.get("metadata", {})
    declared, actual = skill.graph(), display_graph(protocol)
    if (meta.get("yichen-protocol") != protocol.protocol_id or meta.get("version") != protocol.version
            or declared["status"] != "available"
            or sequence_canonical_hash({key: declared[key] for key in ("nodes", "edges")})
            != sequence_canonical_hash({key: actual[key] for key in ("nodes", "edges")})):
        raise ValueError("The official Skill package differs from the current registered graph")
    if protocol.protocol_id == WORKBENCH_CONTROL_GUIDE_ID:
        body = next((node.instruction for node in protocol.nodes if node.node_id == WORKBENCH_USE_PURPOSE), "")
        if skill.body.strip() != body.strip():
            raise ValueError("The Workbench Skill package differs from its compiled guidance")
    if protocol.protocol_id == NOTE_SKILL_ID and skill.body != protocol.nodes[0].instruction:
        raise ValueError("The Notes Skill package differs from its registered instructions")
    return name, skill
