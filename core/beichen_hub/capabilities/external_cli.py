"""Delegate one explicit task. The caller and its execution journal stay in Beichen."""
from __future__ import annotations

from hashlib import sha256
from uuid import uuid4

from core.shared.official_cli_wire import CLI_IDS, CLI_IMAGE_PROMPT_BYTES, cli_text_valid

from ..contracts import (
    CapabilityDefinition, CapabilityPolicyDecision, CapabilityPolicyOutcome, CapabilitySideEffect, new_attachment_id,
)
from ..errors import HubRuntimeError
from .packages import EXTERNAL_CLI_PACKAGE_ID
from .provider import CapabilityRegistration


class _Delegate:
    def __init__(self, owner, drawing):
        self.owner, self.drawing = owner, drawing

    def evaluate(self, request, definition, context):
        arguments = request.arguments
        target = "codex" if self.drawing else arguments.get("cli_id")
        if target not in CLI_IDS or not cli_text_valid(arguments.get("prompt"), CLI_IMAGE_PROMPT_BYTES):
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY,
                code="external_cli_invalid_prompt", message="需要明确的 CLI 和不超过 4096 字节的任务正文。")
        label = self.owner.service().enabled_options().get(target)
        if not label:
            return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.DENY, code="external_cli_unavailable",
                message="请先安装对应官方 CLI，在星核熔炉的外部cli介入页启用并完成登录。")
        action = "生成一张图片" if self.drawing else "执行文字任务"
        return CapabilityPolicyDecision(outcome=CapabilityPolicyOutcome.REQUIRE_CONFIRMATION,
            code="external_cli_confirmation", message="仅发送以下任务正文给外部 CLI，可能消耗该账号额度。",
            confirmation_subject=f"{label}：{action}\n{arguments['prompt']}")

    def execute(self, arguments, context):
        from core.shared.official_cli_agents import OfficialCliError
        from core.shared.official_cli_image import generate_codex_image

        service = self.owner.service()
        try:
            if not self.drawing:
                reply = service.run(arguments["cli_id"], arguments["prompt"], cancelled=context.is_cancelled)
                return {"status": "completed", "reply": reply}
            data = generate_codex_image(service, arguments["prompt"], cancelled=context.is_cancelled)
            attachment = self.owner.publish(data)
            return {"status": "prepared", "sha256": sha256(data).hexdigest(), "size_bytes": len(data),
                    "_response_attachments": [attachment]}
        except OfficialCliError as exc:
            raise HubRuntimeError(exc.code, "未取得可确认的 CLI 结果。不要自动重试或声称已交付。") from None
        except (OSError, ValueError, RuntimeError):
            raise HubRuntimeError("external_cli_delivery_unknown", "外部结果未确认送达，请勿重复执行。") from None


class ExternalCliProvider:
    provider_id = "beichen.external_cli"

    def __init__(self, official_cli, artifacts):
        self._official_cli, self.artifacts = official_cli, artifacts

    def service(self):
        return self._official_cli

    def publish(self, data):
        from core.shared.official_cli_files import write_cli_file

        filename = f"codex-{uuid4().hex}.png"
        path = self.artifacts.artifact_dir / filename
        write_cli_file(path, data, create_only=True)
        self.artifacts.validate_local_path(str(path))
        self.artifacts.mark_temporary_output(path)
        return {"attachment_id": new_attachment_id(), "media_type": "image", "filename": filename,
                "mime_type": "image/png", "size_bytes": len(data),
                "locators": [{"kind": "local_path", "value": str(path), "temporary": True}]}

    def load(self):
        for operation, name, description in (
            ("run", "external_cli_run", "仅在用户要求时把一段独立文字交给指定官方 CLI，返回最终文本；不带历史、附件或本机文件，不可代替绘图。"),
            ("draw", "gpt_image_generate", "调用 GPT 绘画。将一张经核实的 PNG 附在当前回复，不发送原件或历史；prepared 不代表用户已经看到。"),
        ):
            drawing = operation == "draw"
            properties = {"prompt": {"type": "string", "minLength": 1, "maxLength": CLI_IMAGE_PROMPT_BYTES,
                                     "description": "本次单独发送的内容，最多 4096 个 UTF-8 字节。"}}
            if not drawing:
                properties["cli_id"] = {"type": "string", "enum": sorted(CLI_IDS)}
            definition = CapabilityDefinition(
                capability_id=f"beichen.external_cli.{operation}", llm_name=name,
                description=description, package_id=EXTERNAL_CLI_PACKAGE_ID,
                side_effect=CapabilitySideEffect.EXTERNAL, timeout_seconds=260,
                input_schema={"type": "object", "properties": properties, "required": list(properties),
                              "additionalProperties": False}, output_schema={"type": "object"})
            handler = _Delegate(self, drawing)
            yield CapabilityRegistration(definition, handler, guard=handler, manual_confirmation_only=True)
