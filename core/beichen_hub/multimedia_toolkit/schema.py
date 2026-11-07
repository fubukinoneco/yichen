"""Public contracts for the three media tools."""

from copy import deepcopy


SOURCE = {
    "type": "object",
    "description": "Exact current attachment_id, an already authorized file path, or a public HTTP(S) URL. A path is not a permission grant.",
    "properties": {
        "attachment_id": {"type": "string", "minLength": 1, "maxLength": 128},
        "path": {"type": "string", "minLength": 1, "maxLength": 4096},
        "url": {"type": "string", "minLength": 1, "maxLength": 8192},
    },
    "oneOf": [{"required": [name]} for name in ("attachment_id", "path", "url")],
    "additionalProperties": False,
}
MATERIAL_REF = {"type": "string", "pattern": "^media_[0-9a-f]{32}$"}
RANGE = {
    "type": "object",
    "properties": {
        "start_seconds": {"type": "number", "minimum": 0},
        "end_seconds": {"type": "number", "exclusiveMinimum": 0},
    },
    "required": ["start_seconds", "end_seconds"],
    "additionalProperties": False,
}


def read_media_input_schema() -> dict:
    return {
        "type": "object",
        "properties": {
            "source": deepcopy(SOURCE),
            "material_ref": deepcopy(MATERIAL_REF),
            "subtitle_source": deepcopy(SOURCE),
            "language": {"type": "string", "pattern": "^[a-zA-Z0-9-]{1,32}$", "default": "zh"},
            "transcribe_if_needed": {"type": "boolean", "default": True},
            "start_seconds": {"type": "number", "minimum": 0, "default": 0},
            "max_audio_seconds": {"type": "number", "exclusiveMinimum": 0, "maximum": 1800, "default": 600},
        },
        "oneOf": [{"required": ["source"]}, {"required": ["material_ref"]}],
        "additionalProperties": False,
    }


def read_segments_input_schema() -> dict:
    return {
        "type": "object",
        "properties": {
            "material_ref": deepcopy(MATERIAL_REF),
            "ranges": {"type": "array", "items": deepcopy(RANGE), "minItems": 1, "maxItems": 32},
            "segment_refs": {"type": "array", "items": {"type": "string", "pattern": "^media_[0-9a-f]{32}:segment:[0-9a-f]{24}$"}, "minItems": 1, "maxItems": 32, "uniqueItems": True},
            "cursor": {"type": "string", "pattern": "^[0-9a-f]{16}:[0-9]+:[0-9]+$"},
            "max_segments": {"type": "integer", "minimum": 1, "maximum": 100, "default": 40},
        },
        "required": ["material_ref"],
        "oneOf": [{"required": ["ranges"]}, {"required": ["segment_refs"]}],
        "additionalProperties": False,
    }


def extract_frames_input_schema() -> dict:
    return {
        "type": "object",
        "properties": {
            "material_ref": deepcopy(MATERIAL_REF),
            "times_seconds": {"type": "array", "items": {"type": "number", "minimum": 0}, "minItems": 1, "maxItems": 32, "uniqueItems": True},
            "max_width": {"type": "integer", "minimum": 64, "maximum": 1920, "default": 1280},
        },
        "required": ["material_ref", "times_seconds"],
        "additionalProperties": False,
    }
