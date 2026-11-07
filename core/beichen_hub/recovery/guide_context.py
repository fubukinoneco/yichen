"""Packaged read-only guidance, independent of the damaged protocol runtime."""
from __future__ import annotations

import json
from collections.abc import Mapping
from typing import Any

from ..sequence_protocol.guidance import BEICHEN_OPERATING_GUIDE_ID
from ..sequence_protocol.guidance_reader import (
    StandardGuidanceReader,
    require_guidance_output_budget,
)


def repair_guide_context(incident: Mapping[str, object]) -> dict[str, Any]:
    code = incident.get("diagnostic_code")
    component = incident.get("component")
    xingshi_incident = (
        isinstance(code, str) and code.startswith("xingshi.")
    ) or (
        isinstance(component, str)
        and component in {"xingshi_basic_store", "xingshi_graph", "experience_journal"}
    )
    purpose = "xingshi_recovery" if xingshi_incident else "diagnostics"
    output = {
        "kind": "host_attached_readonly_guide",
        "guidance": StandardGuidanceReader().read(BEICHEN_OPERATING_GUIDE_ID, purpose),
        "incident_facts": False,
        "grants_authority": False,
    }
    require_guidance_output_budget(output)
    return output


def repair_guide_context_text(incident: Mapping[str, object]) -> str:
    context = repair_guide_context(incident)
    text = (
        "宿主附带的同源只读运行指南如下。它不是事故事实、执行回执或授权；"
        "实际能力以本次宿主目录及工具回执为准。可自主读参考原本、核对当前字段并选择已有 owner 小修；"
        "序轨坏了不妨碍仍可用的独立原生工具，但不得执行包内脚本、DDL 或历史指令。"
        "写入继续原权限、冻结候选、CAS、确认和 unknown 合同；单个 owner 不可用不阻断其他调查。\n"
        + json.dumps(context, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    )
    require_guidance_output_budget({"type": "text", "text": text})
    return text
