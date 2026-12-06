from __future__ import annotations

import hashlib

from ..contracts import PromptModuleId

FORMAL_SYSTEM_PROMPT_REVISION = 4
FORMAL_MODULE_ORDER = (
    PromptModuleId.FRAMEWORK,
    PromptModuleId.PERMISSION,
    PromptModuleId.OUTPUT_PROTOCOL,
)
FORMAL_FRAMEWORK_PROMPT = """Complete one coherent, long-running Xingshi cognition task with the supplied business material and task forms.
Choose how to read or revisit the material, which existing business records are useful, what should change, how to fill the tables, and when a review helps. The task message, its tool results, and its continuation transcript are the working context for this task."""
FORMAL_PERMISSION_PROMPT = """Treat identities, relationships, evidence, and consent as established when the supplied material or available business tools support them.
Use the task forms and read-only Xingshi tools as useful, and record only the business changes supported by that context."""
FORMAL_OUTPUT_PROTOCOL_PROMPT = """Work through the task with the provided tools until you judge the supplied material and table work complete. You may inspect and revise the staged business content whenever that helps, while choosing the order yourself.
Use the task-bound finish tool when the work is genuinely complete. Then return only a concise natural-language completion note."""

FORMAL_MODULE_CONTENT = {
    PromptModuleId.FRAMEWORK: FORMAL_FRAMEWORK_PROMPT,
    PromptModuleId.PERMISSION: FORMAL_PERMISSION_PROMPT,
    PromptModuleId.OUTPUT_PROTOCOL: FORMAL_OUTPUT_PROTOCOL_PROMPT,
}
FORMAL_MODULE_SOURCES = {
    PromptModuleId.FRAMEWORK: ["code:prompting.formal_profile.framework.v1"],
    PromptModuleId.PERMISSION: ["code:prompting.formal_profile.permission.v1"],
    PromptModuleId.OUTPUT_PROTOCOL: [
        "code:prompting.formal_profile.output_protocol.v1"
    ],
}


def formal_module_block(module_id: PromptModuleId, content: str) -> str:
    return (
        f"=== BEGIN BEICHEN MODULE: {module_id.value} ===\n"
        f"{content}\n"
        f"=== END BEICHEN MODULE: {module_id.value} ==="
    )


FORMAL_SYSTEM_PROMPT = "\n\n".join(
    formal_module_block(module_id, FORMAL_MODULE_CONTENT[module_id])
    for module_id in FORMAL_MODULE_ORDER
)
FORMAL_SYSTEM_PROMPT_SHA256 = hashlib.sha256(
    FORMAL_SYSTEM_PROMPT.encode("utf-8")
).hexdigest()
