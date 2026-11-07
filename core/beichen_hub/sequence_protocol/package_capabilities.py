"""Package operations use the existing catalog, disclosure, effect and receipt path."""
from __future__ import annotations

from typing import Any

from ..capabilities.execution_evidence import ToolEffectReceipt
from ..capabilities.provider import CapabilityHandlerResult, CapabilityRegistration
from ..contracts import AbilityProtocol, CapabilityDefinition, CapabilitySideEffect, canonical_json_hash, utc_now
from ..errors import HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED, HubRuntimeError
from .package_manifest import PackageReference, PackageRequirement
from .package_materials import AttachmentMaterial, MAX_TEXT_MATERIALS, TextMaterial
from .package_protocols import PackageProtocolDeclaration


class SequencePackageHandler:
    def __init__(self, service: Any, action: str) -> None:
        self.service = service
        self.action = action

    def execute(self, arguments: dict[str, Any], context: Any) -> Any:
        try:
            if self.action == "inspect":
                return self.service.inspect(arguments["candidate_id"])
            if not context.current_execution_id:
                raise ValueError("Package effects require the original authorized tool operation")
            if self.action == "create":
                result = self.service.create(arguments, context)
            elif self.action == "import":
                result = self.service.import_attachment(arguments["attachment_id"], context)
            elif self.action == "wrap":
                result = self.service.wrap(arguments["kind"], arguments["ref_id"], context)
            else:
                result = self.service.export(arguments["kind"], arguments["id"], context, version=arguments.get("version"))
                from ..contracts import AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference
                attachment = AttachmentReference(media_type=AttachmentMediaType.FILE, filename=result["filename"], mime_type="application/zip",
                    size_bytes=self.service.artifact_path(result["artifact_id"]).stat().st_size,
                    locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(self.service.artifact_path(result["artifact_id"])))])
                result["_response_attachments"] = [attachment.model_dump(mode="json")]
            # Export verifies the actual ZIP against the original candidate without rewriting it.
            durable = (self.service.inspect_export(result["candidate_id"], result["artifact_id"])
                       if self.action == "export" else self.service.inspect(result["candidate_id"]))
            return CapabilityHandlerResult(output=result, effect_receipt=ToolEffectReceipt(
                receipt_id=f"sequence_package:{result['manifest_hash']}", owner_id="beichen.sequence_protocol",
                effect_identity=f"sequence_package:{self.action}:{context.current_execution_id}", committed_at=utc_now(),
                result_ref=f"sequence_package:{result['candidate_id']}", result_hash=canonical_json_hash(durable)))
        except (ValueError, KeyError, OSError) as exc:
            raise HubRuntimeError(HUB_SEQUENCE_PROTOCOL_PACKAGE_STORE_FAILED, "The declared package input or material is invalid; no execution authority was created.") from exc


class SequencePackageCapabilityProvider:
    provider_id = "beichen.sequence_packages"

    def __init__(self, service: Any) -> None:
        self.service = service

    def load(self) -> tuple[CapabilityRegistration, ...]:
        identifier = {"type": "string", "minLength": 1, "maxLength": 512}
        schemas = {}
        for model in (AbilityProtocol, AttachmentMaterial, TextMaterial, PackageReference, PackageRequirement, PackageProtocolDeclaration):
            document = model.model_json_schema()
            schemas.update(document.pop("$defs", {}))
            schemas[model.__name__] = document
        actions = {
            "create": ({"definition": {"$ref": "#/$defs/AbilityProtocol"},
                "materials": {"type": "array", "maxItems": 8, "items": {"$ref": "#/$defs/AttachmentMaterial"}},
                "text_materials": {"type": "array", "maxItems": MAX_TEXT_MATERIALS, "items": {"$ref": "#/$defs/TextMaterial"}},
                "references": {"type": "array", "maxItems": 4096, "items": {"$ref": "#/$defs/PackageReference"}},
                "nested_protocols": {"type": "array", "maxItems": 4096, "items": {"$ref": "#/$defs/PackageProtocolDeclaration"}},
                "required_paths": {"type": "array", "maxItems": 4096, "items": identifier},
                "requirements": {"type": "array", "maxItems": 128, "items": {"$ref": "#/$defs/PackageRequirement"}}}, ["definition"],
                "将结构化能力图与当前对话附件或 text_materials 声明 UTF8 文本树封装为标准包候选。文本树限 128 文件、单文件 1 MiB、合计 4 MiB；与附件重复路径拒绝，不覆盖。原附件完整保留 SCRIPT/MCP/嵌套 SKILL 与合法二进制 bytes；只存被动材料，不登记、不执行、不连接。文件放 materials/；引用和依赖须明确声明，secret/外部环境只能声明要求。"),
            "import": ({"attachment_id": identifier}, ["attachment_id"],
                "从当前对话精确附件 ID 导入标准 ZIP 到原 PackageStore 被动候选。校验全部 bytes/hash、路径和依赖完整性；已导入不等于已登记或可执行，不接受路径或审批字符串。"),
            "inspect": ({"candidate_id": identifier}, ["candidate_id"],
                "核对标准包候选的原字节、图、引用摘要、缺失材料及环境要求。不会产生工具权限或执行能力。"),
            "wrap": ({"kind": {"type": "string", "enum": ["tool", "mcp", "skill", "script", "frontend", "memory"]}, "ref_id": identifier}, ["kind", "ref_id"],
                "将当前原接口目录的工具/MCP/skill 等定义包装为不可执行能力候选；完整保留声明的 skill 目录，缺失内部依赖明确未解决。原接口运行环境另行绑定，不因打包自动授予能力。"),
            "export": ({"kind": {"type": "string", "enum": ["candidate", "protocol", "tool", "mcp", "skill", "script", "frontend", "memory"]}, "id": identifier,
                "version": {"type": "string", "minLength": 1, "maxLength": 64}}, ["kind", "id"],
                "导出原 PackageStore 精确候选、协议原接纳历史（包括已撤回）或当前原接口为标准 ZIP 并投递附件；protocol 可指定 version，不替换为当前版本、不恢复活动。材料完整不创建执行权限。"),
        }
        return tuple(CapabilityRegistration(definition=CapabilityDefinition(
            capability_id=f"beichen.sequence.{action}_package", llm_name=f"beichen_sequence_{action}_package", description=description,
            input_schema={"type": "object", "properties": properties, "required": required, "additionalProperties": False, "$defs": schemas},
            output_schema={"type": "object"}, strict=False,
            canonical_action_ref=None if action == "inspect" else "workspace.write",
            side_effect=CapabilitySideEffect.READ if action == "inspect" else CapabilitySideEffect.WRITE),
            handler=SequencePackageHandler(self.service, action))
            for action, (properties, required, description) in actions.items())
