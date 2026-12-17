"""Expose the installed note-organizing Skill from the ordinary Sequence owner."""
from core.shared.note_skill_contract import NOTE_SKILL_ID, NOTE_SKILL_VERSION, NOTE_TOOLS_GROUP

from ..contracts import AbilityProtocol, ProtocolDisclosure, ProtocolNode, ProtocolNodeType
from .official_skills import ROOT
from .package_archive import read_owned_file
from .registry import StaticAbilityProtocolProvider
from .standard_skill import read_standard_skill


def note_organizing_protocol_provider() -> StaticAbilityProtocolProvider:
    name = "note-organizing"
    directory = ROOT / name
    skill = read_standard_skill({leaf: read_owned_file(directory / leaf) for leaf in ("SKILL.md", "flow.json")},
                                directory_name=name)
    return StaticAbilityProtocolProvider("beichen.note_organizing", (AbilityProtocol(
        protocol_id=NOTE_SKILL_ID, protocol_name="笔记整理", version=NOTE_SKILL_VERSION,
        description=skill.metadata["description"], disclosure=ProtocolDisclosure.ON_REQUEST,
        entry_node="task", nodes=[ProtocolNode(node_id="task", node_type=ProtocolNodeType.OUTPUT,
            title="笔记整理三层任务说明", instruction=skill.body,
            metadata={"argument_bindings": {"instructions": {"literal": skill.body},
                                            "tool_package_id": {"literal": NOTE_TOOLS_GROUP}}})],
        bindings=[], allowed_node_types=(ProtocolNodeType.OUTPUT,),
        when_to_use="用户要整理三星 SDOCX、华为 HiNote、经典 OneNote、手批 PDF 或笔记照片，需逐页识读、放大旁批或导出复习稿时。",
        when_not_to_use="通用图片、扫描件或文档格式转换；没有能读取的实际笔记素材时不得假装识别。",
        output_contract="仅返回当前宿主的笔记流程和专用工具目录，不自动调用工具，不授予权限，不新建模型。",
        metadata={"input_schema": {"type": "object", "additionalProperties": False}},
        tags=["notes", "study", "document", "sdocx", "hinote", "onenote"],
    ),))
