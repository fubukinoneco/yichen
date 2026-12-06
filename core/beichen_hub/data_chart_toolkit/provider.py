"""Two fixed operations in their own discoverable tool package."""

from __future__ import annotations

from pathlib import Path
from typing import Any

from ..capabilities.provider import CapabilityRegistration, ToolExecutionContext
from ..contracts import CapabilityDefinition, CapabilitySideEffect
from .schema import design_input_schema, render_input_schema
from .service import DataChartService


class _ChartHandler:
    def __init__(self, service: DataChartService, operation: str) -> None:
        self.service, self.operation = service, operation

    def execute(self, arguments: dict[str, Any], context: ToolExecutionContext) -> dict[str, Any]:
        return self.service.execute(self.operation, arguments, context)


class DataChartCapabilityProvider:
    provider_id = "beichen.data_chart"

    def __init__(self, artifact_root: Path, *, service: DataChartService | None = None) -> None:
        self.service = service or DataChartService(artifact_root)

    def load(self) -> tuple[CapabilityRegistration, ...]:
        return tuple(CapabilityRegistration(
            definition=CapabilityDefinition(
                capability_id=f"beichen.data_chart.{operation}", llm_name=f"data_chart_{operation}",
                description=description, package_id="beichen.tools.data_chart",
                side_effect=CapabilitySideEffect.PROCESS, timeout_seconds=610,
                input_schema=design_input_schema() if operation == "design_stage" else render_input_schema(),
                output_schema={"type": "object"},
            ), handler=_ChartHandler(self.service, operation),
        ) for operation, description in (
            ("design_stage", "数据图表设计的固定执行工具：navigate 返回完整图型导航，select 仅披露所选登记表，submit 直接生成 PNG，exit 可以不画图。沿同一运行和 session 使用；branch 填导航完整叶子 ID，id 为自定实例 ID。PNG沿原回复附件链处理；不调用模型，不接受任意路径或代码。"),
            ("render", "独立复用固定绘图器。原十四类图需id/type/title/prototype/purpose/limits/data；text_custom/reading/table仅id/type/data，原文引用与布局分离，不填无关note或论证字段。纯文本和表格优先一张、最多两张同稿PNG，超限失败保留文本，不截文或缩小字号。data遵循所选合同；输出目录由宿主决定，PNG沿原回复附件链处理。正常能力submit已出图，不再额外调用本工具。"),
        ))
