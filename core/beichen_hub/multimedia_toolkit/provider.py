"""Three standard tools in the independent Beichen multimedia package."""

from pathlib import Path
from typing import Any

from ..capabilities.engineering.scope import EngineeringScopeResolver
from ..capabilities.provider import CapabilityHandlerResult, CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityDefinition, CapabilitySideEffect
from ..contracts.capability import MAX_TOOL_MODEL_ATTACHMENT_BYTES
from .schema import extract_frames_input_schema, read_media_input_schema, read_segments_input_schema
from .service import MultimediaService
from .runtime import MediaRuntime


class _MediaHandler:
    def __init__(self, service: MultimediaService, operation: str) -> None:
        self.service, self.operation = service, operation

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict | CapabilityHandlerResult:
        return self.service.execute(self.operation, arguments, context)


class MultimediaCapabilityProvider:
    provider_id = "beichen.multimedia"

    def __init__(self, cache_root: Path, resolver: EngineeringScopeResolver,
                 transcribe_file, *, service: MultimediaService | None = None,
                 transcribe_local_file=None,
                 program_root: Path | None = None,
                 model_image_max_bytes: int = MAX_TOOL_MODEL_ATTACHMENT_BYTES) -> None:
        self.service = service or MultimediaService(program_root or MediaRuntime.bundled_program_root(), cache_root,
            resolver, transcribe_file, transcribe_local_file=transcribe_local_file,
            model_image_max_bytes=model_image_max_bytes)

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return tuple(CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=f"beichen.multimedia.{operation}", llm_name=f"multimedia_{operation}",
                description=description, package_id="beichen.tools.multimedia",
                side_effect=CapabilitySideEffect.PROCESS, timeout_seconds=610,
                input_schema=schema(), output_schema={"type": "object"},
            ), handler=_MediaHandler(self.service, operation),
        ) for operation, schema, description in (
            ("read_media", read_media_input_schema,
             "读取音视频：检查真实附件/已授权文件/公共URL来源、探测时长与轨道，优先已有字幕。易辰原生会话的本地保底只用已接纳的本机STT，不回退到云端；其他入口沿原工具和语音角色授权。输入路径不授予权限，不借浏览器cookie、不绕登录限制。返回材料引用与覆盖范围，再用read_segments读取原文；长音频按next_start_seconds续读，不能把partial当全文。STT仅块级时间，不是逐句时间。字幕language用于选择字幕，STT语言沿内置设置。缓存建立后固定10分钟，读取不续期。视频仅在需要画面证据时用extract_frames。"),
            ("read_segments", read_segments_input_schema,
             "读取材料片段：按批量时间范围或稳定segment_refs读取真实字幕/STT原文，返回segment_ref、媒体位置、来源与时间精度。范围命中的是相交字幕或音频块，不伪造句级对齐。按宿主读取预算分页，next_cursor绑定同一材料、选择与片段快照；补录改变结果时须重新开始。text_start/text_end是原段Unicode码点半开区间；连续片段需按引用拼接。读取不续期，过期重新授权读取来源。"),
            ("extract_frames", extract_frames_input_schema,
             "按需批量抽帧：从材料真实视频轨按times_seconds生成PNG和稳定frame_ref，帧走北辰正常图片附件输入，仅供模型，不自动发给用户。启用可用视觉角色时沿原视觉转述，不另设路由。时间是请求seek位置，不是原帧PTS；生成引用不等于模型看到了画面。每次最多提供8帧，超限只按remaining_times_seconds补读仍需的帧。缓存建立后10分钟到期，抽帧不续期。"),
        ))
