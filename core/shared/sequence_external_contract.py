"""Wire limits and released schemas for external Sequence use, not authority."""

SEQUENCE_HOST_ROUTE = "llm-workbench-conversation-sequence"
SEQUENCE_HOST_OPERATION = "llm.workbench.sequence.external"
MEDIA_PLAN_ID = "beichen.media.reading"
MEDIA_PLAN_VERSION = "1.0.0"
CHART_DESIGN_ID = "beichen.data_chart.design"
CHART_DESIGN_VERSION = "0.0.0"
MAX_SEQUENCE_INPUT_BYTES = 64 * 1024
MAX_SEQUENCE_RESULT_BYTES = 128 * 1024
MAX_SEQUENCE_IMAGE_BYTES = 8 * 1024 * 1024
MAX_SEQUENCE_CHUNK_BYTES = 384 * 1024


def media_plan_input_schema() -> dict:
    return {
        "type": "object",
        "properties": {"purpose": {"enum": ["video_detailed", "video_brief", "audio_detailed", "audio_brief"]}},
        "required": ["purpose"], "additionalProperties": False,
    }
