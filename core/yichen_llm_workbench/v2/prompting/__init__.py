"""Workbench prompt assembly; role and format selection stay with the host."""

from typing import TYPE_CHECKING

from .contributions import (
    PromptContribution,
    PromptContributionProjection,
    PromptContributionScope,
    PromptContributionSnapshot,
    PromptContributionSource,
    PromptMode,
    PromptSlot,
    RequiredPromptContributionUnavailable,
)
from .materials import (
    APPROVAL,
    COMMUNICATION,
    CONVERSATION,
    CONVERSATION_DELEGATED,
    CONVERSATION_RELATIONS,
    CONVERSATION_TOOLS,
    DELEGATION,
    IDENTITY,
    ROLE_GUIDANCE,
    TASK_COMPACTION,
    TASK_DELEGATED_SCOPE,
    TOOLS,
    TRUST,
    WORK,
    AgentRole,
)
from .task_codec import (
    TASK_CHILD_ACTIONS,
    TASK_CHILD_TERMINAL,
    TASK_CONSULTATION_AND_CHECKS,
    TASK_ENVELOPE,
    TASK_MODE,
    TASK_ROOT_TERMINAL,
    task_terminal_example,
)

if TYPE_CHECKING:
    from ..tools.descriptors import UnifiedToolDescriptor


PROMPT_MATERIAL_REF = "workbench.prompt-material.v1"


def _assemble(*sections: str) -> str:
    return "\n\n".join(section for section in sections if section)


_WORKBENCH_BASE = _assemble(IDENTITY, TRUST, WORK)
_TASK_SYSTEM = tuple(
    _assemble(
        _WORKBENCH_BASE,
        TOOLS,
        DELEGATION,
        TASK_MODE,
        TASK_ENVELOPE,
        TASK_CHILD_ACTIONS,
        terminal,
        TASK_CONSULTATION_AND_CHECKS,
    )
    for terminal in (TASK_ROOT_TERMINAL, TASK_CHILD_TERMINAL)
)
_CONVERSATION_SYSTEM = {
    (delegated, role): _assemble(
        _WORKBENCH_BASE,
        CONVERSATION_TOOLS,
        DELEGATION,
        CONVERSATION,
        CONVERSATION_RELATIONS,
        CONVERSATION_DELEGATED if delegated else "",
        ROLE_GUIDANCE[role],
        COMMUNICATION,
    )
    for delegated in (False, True)
    for role in AgentRole
}
_APPROVAL_SYSTEM = _assemble(APPROVAL, TRUST)


def task_system_instruction(*, child_result: bool = False) -> str:
    return _TASK_SYSTEM[child_result]


def conversation_system_instruction(
    *, delegated: bool = False, role: AgentRole = AgentRole.GENERAL,
) -> str:
    if type(role) is not AgentRole or type(delegated) is not bool:
        raise ValueError("invalid Workbench conversation prompt role")
    return _CONVERSATION_SYSTEM[delegated, role]


def approval_system_instruction() -> str:
    return _APPROVAL_SYSTEM


def task_delegated_scope_instruction() -> str:
    return TASK_DELEGATED_SCOPE


def task_compaction_system_instruction() -> str:
    return TASK_COMPACTION


def task_tool_prompt_record(descriptor: "UnifiedToolDescriptor") -> dict:
    """Project a disclosed descriptor, not its host binding or permissions."""
    from ..contracts import _thaw_json_containers

    return {
        "descriptor_ref": descriptor.descriptor_ref,
        "name": descriptor.display_name,
        "description": descriptor.description,
        "input_schema": _thaw_json_containers(descriptor.input_schema),
        "required_capability_refs": list(descriptor.required_capability_refs),
    }


__all__ = [
    "AgentRole",
    "PROMPT_MATERIAL_REF",
    "PromptContribution",
    "PromptContributionProjection",
    "PromptContributionScope",
    "PromptContributionSnapshot",
    "PromptContributionSource",
    "PromptMode",
    "PromptSlot",
    "RequiredPromptContributionUnavailable",
    "approval_system_instruction",
    "conversation_system_instruction",
    "task_compaction_system_instruction",
    "task_delegated_scope_instruction",
    "task_system_instruction",
    "task_terminal_example",
    "task_tool_prompt_record",
]
