"""Formal Beichen author operations for display-only tool directory metadata."""
from __future__ import annotations

from typing import Any

from ..contracts import CapabilityDefinition, CapabilitySideEffect, canonical_json_hash
from ..errors import HubRuntimeError
from .disclosure_directory import CapabilityDisclosureDirectory, DirectoryEdit, DIRECTORY_INVALID
from .execution_evidence import ToolEffectReceipt
from .provider import CapabilityHandlerResult, CapabilityRegistration


class _DirectoryHandler:
    def __init__(self, directory: CapabilityDisclosureDirectory, *, write: bool) -> None:
        self.directory, self.write = directory, write

    def execute(self, arguments: dict[str, Any], context: Any) -> Any:
        try:
            if not self.write:
                return self.directory.inspect(self.directory.current_definitions(context))
            result = self.directory.edit(arguments, context)
            return CapabilityHandlerResult(output=result, effect_receipt=ToolEffectReceipt(
                receipt_id=f"tool_directory:{result['operation_id']}", owner_id="beichen.tools.directory",
                effect_identity=f"tool_directory:{result['operation_id']}", committed_at=result["committed_at"],
                result_ref=f"tool_directory:{result['revision']}", result_hash=canonical_json_hash(result)))
        except (ValueError, KeyError) as exc:
            raise HubRuntimeError(DIRECTORY_INVALID, "The disclosure directory input is invalid; no tool or permission changed.") from exc


class CapabilityDirectoryProvider:
    provider_id = "beichen.tool_directory"

    def __init__(self, directory: CapabilityDisclosureDirectory) -> None:
        self.directory = directory

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return (
            CapabilityRegistration(definition=CapabilityDefinition(
                capability_id="beichen.tools.inspect_directory", llm_name="beichen_tools_inspect_directory",
                description="读取普通工具披露目录的当前修订、分组及工具主归属引用。这些是展示元数据，不是执行定义或授权。",
                input_schema={"type": "object", "properties": {}, "additionalProperties": False},
                output_schema={"type": "object"}, side_effect=CapabilitySideEffect.READ),
                handler=_DirectoryHandler(self.directory, write=False)),
            CapabilityRegistration(definition=CapabilityDefinition(
                capability_id="beichen.tools.edit_directory", llm_name="beichen_tools_edit_directory",
                description="使用 inspect_directory 返回的修订，以 CAS 创建、修改、改名或移动披露分组，调整工具主归属，提交完整同级/成员顺序，或移除空组。此处 package ID 只标识展示分组，不是执行材料工具 ID。不会登记或撤销工具、改变身份/pin/权限、重载执行注册表或修改能力节点；沿用北辰原 workspace.write 治理。",
                input_schema=DirectoryEdit.model_json_schema(), output_schema={"type": "object"}, strict=False,
                side_effect=CapabilitySideEffect.WRITE, canonical_action_ref="workspace.write"),
                handler=_DirectoryHandler(self.directory, write=True)),
        )
