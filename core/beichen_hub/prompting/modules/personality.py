from __future__ import annotations


def render_personality(
    personality: str,
    work_mode_prompt: str,
) -> str:
    sections: list[str] = []
    if personality:
        sections.append(f"[总人格]\n{personality}")
    if work_mode_prompt:
        sections.append(f"[当前工作模式补充]\n{work_mode_prompt}")
    return "\n\n".join(sections)
