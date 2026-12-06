"""Independent bundled data-chart design ability, backed by fixed chart tools."""

from pathlib import Path

from ...contracts import AbilityProtocol
from ...data_chart_toolkit.schema import design_input_schema
from ..registry import StaticAbilityProtocolProvider


def data_chart_protocol_provider() -> StaticAbilityProtocolProvider:
    protocol = AbilityProtocol.model_validate_json(
        Path(__file__).with_name("protocol.json").read_text(encoding="utf-8")
    )
    protocol.metadata["input_schema"] = design_input_schema()
    return StaticAbilityProtocolProvider("beichen.data_chart_design", (protocol,))
