"""Pure OpenAI wire conversions, independent of either execution subsystem."""

from __future__ import annotations

from copy import deepcopy
from dataclasses import dataclass
from hashlib import sha256
from itertools import combinations
import json
import re
from time import monotonic_ns
from typing import Any
from urllib.parse import urlsplit


_ANNOTATIONS = {"title", "description"}
_SCHEMA_KEYS = _ANNOTATIONS | {
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "anyOf",
    "$defs",
    "$ref",
    "enum",
    "pattern",
    "format",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minItems",
    "maxItems",
    "minLength",
    "maxLength",
}
_TYPES = {"object", "array", "string", "number", "integer", "boolean", "null"}
_FORMATS = {
    "date-time",
    "time",
    "date",
    "duration",
    "email",
    "hostname",
    "ipv4",
    "ipv6",
    "uuid",
}
_FINE_TUNED_UNSUPPORTED = {
    "minLength",
    "maxLength",
    "pattern",
    "format",
    "minimum",
    "maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "multipleOf",
    "minItems",
    "maxItems",
}
_REASONING_MODEL = re.compile(
    r"(?P<family>gpt-6-(?:astra|sol|luna)|gpt-6\.1-(?:sol|terra)|"
    r"gpt-5(?:\.1|\.2|-mini|-nano)?|o1(?:-mini|-preview)?|o3(?:-mini)?|o4-mini)"
    r"(?:-\d{4}-\d{2}-\d{2})?\Z"
)
RESPONSES_REPLAY_KEY = "openai_responses_replay"
_GPT61_EFFORTS = ("low", "medium", "high", "xhigh", "max")


def reasoning_model_family(model: str) -> str | None:
    matched = _REASONING_MODEL.fullmatch(model)
    return matched["family"] if matched is not None else None


def reasoning_effort_options(model: str) -> tuple[str, ...] | None:
    family = reasoning_model_family(model)
    if family in {"gpt-6-astra", "gpt-6.1-sol"}:
        return _GPT61_EFFORTS
    if family in {"gpt-6.1-terra", "gpt-6-sol", "gpt-6-luna"}:
        return ("none", *_GPT61_EFFORTS)
    return None


def is_official_openai_url(base_url: str) -> bool:
    try:
        value = urlsplit(base_url)
        return (
            value.scheme == "https"
            and value.hostname == "api.openai.com"
            and value.port in {None, 443}
            and value.path.rstrip("/") == "/v1"
            and not (value.username or value.password or value.query or value.fragment)
        )
    except ValueError:
        return False


class _NotLossless(ValueError):
    pass


def _reference(node: dict[str, Any], root: dict[str, Any]) -> dict[str, Any]:
    ref = node.get("$ref")
    if ref == "#":
        return root
    if not isinstance(ref, str) or not ref.startswith("#/$defs/"):
        raise _NotLossless("only local definitions are supported")
    value: Any = root
    for token in ref[2:].split("/"):
        token = token.replace("~1", "/").replace("~0", "~")
        if not isinstance(value, dict) or token not in value:
            raise _NotLossless("unresolved definition")
        value = value[token]
    if not isinstance(value, dict):
        raise _NotLossless("definition must be a schema object")
    return value


def _resolved(node: dict[str, Any], root: dict[str, Any]) -> dict[str, Any]:
    seen: set[int] = set()
    while "$ref" in node:
        if id(node) in seen:
            raise _NotLossless("reference has no concrete schema")
        seen.add(id(node))
        node = _reference(node, root)
    return node


def _allows_null(node: dict[str, Any], root: dict[str, Any]) -> bool:
    node = _resolved(node, root)
    if "enum" in node and None not in node["enum"]:
        return False
    if "anyOf" in node:
        return any(_allows_null(branch, root) for branch in node["anyOf"])
    kind = node.get("type")
    return kind == "null" or isinstance(kind, list) and "null" in kind


def _kinds(node: dict[str, Any], root: dict[str, Any]) -> set[str]:
    node = _resolved(node, root)
    if "anyOf" in node:
        return set().union(*(_kinds(branch, root) for branch in node["anyOf"]))
    kind = node.get("type")
    result = {kind} if isinstance(kind, str) else set(kind or [])
    if "number" in result:
        result.add("integer")
    return result


def _enum_tags(node: dict[str, Any], root: dict[str, Any]) -> dict[str, set[str]]:
    node = _resolved(node, root)
    tags = {}
    for key in node.get("required", []):
        prop = _resolved(node.get("properties", {}).get(key, {}), root)
        enum = prop.get("enum")
        if isinstance(enum, list) and all(isinstance(item, str) for item in enum):
            tags[key] = {json.dumps(item, sort_keys=True) for item in enum}
    return tags


def _disjoint(
    left: dict[str, Any], right: dict[str, Any], root: dict[str, Any]
) -> bool:
    if not (_kinds(left, root) & _kinds(right, root)):
        return True
    left_tags, right_tags = _enum_tags(left, root), _enum_tags(right, root)
    return any(
        not (left_tags[key] & right_tags[key])
        for key in left_tags.keys() & right_tags.keys()
    )


def _project(
    node: Any, root: dict[str, Any], active: set[int]
) -> tuple[dict[str, Any], bool]:
    if not isinstance(node, dict) or set(node) - _SCHEMA_KEYS:
        raise _NotLossless("unsupported schema keyword")
    if id(node) in active:
        return deepcopy(node), True
    active = active | {id(node)}
    result, changed = deepcopy(node), False
    if "$ref" in node:
        if set(node) - (_ANNOTATIONS | {"$ref"}):
            raise _NotLossless("reference constraints cannot be rewritten safely")
        _, changed = _project(_reference(node, root), root, active)
        return result, changed
    if "$defs" in node:
        if not isinstance(node["$defs"], dict):
            raise _NotLossless("definitions must be an object")
        result["$defs"] = {}
        for key, definition in node["$defs"].items():
            result["$defs"][key], delta = _project(definition, root, active)
            changed |= delta
    if "anyOf" in node:
        branches = node["anyOf"]
        if (
            not isinstance(branches, list)
            or not branches
            or set(node) - (_ANNOTATIONS | {"anyOf", "$defs"})
        ):
            raise _NotLossless("unsupported union constraints")
        projected = [_project(branch, root, active) for branch in branches]
        if any(delta for _, delta in projected) and any(
            not _disjoint(left, right, root)
            for left, right in combinations(branches, 2)
        ):
            raise _NotLossless("union has ambiguous omission/null semantics")
        result["anyOf"] = [schema for schema, _ in projected]
        return result, changed or any(delta for _, delta in projected)
    kind = node.get("type")
    kinds = (
        {kind}
        if isinstance(kind, str)
        else set(kind)
        if isinstance(kind, list)
        else set()
    )
    if not kinds or not kinds <= _TYPES:
        raise _NotLossless("a concrete supported type is required")
    if "format" in node and node["format"] not in _FORMATS:
        raise _NotLossless("unsupported string format")
    if "enum" in node and (not isinstance(node["enum"], list) or not node["enum"]):
        raise _NotLossless("invalid enum")
    if "object" in kinds:
        if node.get("additionalProperties") is not False:
            raise _NotLossless("open objects must retain their original schema")
        properties = node.get("properties", {})
        required = node.get("required", [])
        if (
            not isinstance(properties, dict)
            or not isinstance(required, list)
            or any(
                not isinstance(key, str) or key not in properties for key in required
            )
        ):
            raise _NotLossless("invalid object properties")
        result["properties"] = {}
        for key, value in properties.items():
            child, delta = _project(value, root, active)
            if key not in required:
                # Three business states (missing/null/value) cannot fit into two wire states.
                if _allows_null(value, root):
                    raise _NotLossless("optional nullable fields need non-strict mode")
                child, delta = {"anyOf": [child, {"type": "null"}]}, True
            result["properties"][key] = child
            changed |= delta
        result["required"] = list(properties)
    if "array" in kinds:
        result["items"], delta = _project(node.get("items"), root, active)
        changed |= delta
    return result, changed


def _matches_selector(value: Any, node: dict[str, Any], root: dict[str, Any]) -> bool:
    node = _resolved(node, root)
    if "anyOf" in node:
        return any(_matches_selector(value, branch, root) for branch in node["anyOf"])
    kind = (
        "null"
        if value is None
        else "boolean"
        if isinstance(value, bool)
        else "integer"
        if isinstance(value, int)
        else "number"
        if isinstance(value, float)
        else "string"
        if isinstance(value, str)
        else "array"
        if isinstance(value, list)
        else "object"
        if isinstance(value, dict)
        else "unknown"
    )
    if kind not in _kinds(node, root):
        return False
    if "enum" in node and json.dumps(value, sort_keys=True) not in {
        json.dumps(item, sort_keys=True) for item in node["enum"]
    }:
        return False
    return not isinstance(value, dict) or all(
        key in value and json.dumps(value[key], sort_keys=True) in options
        for key, options in _enum_tags(node, root).items()
    )


def _restore(value: Any, node: dict[str, Any], root: dict[str, Any]) -> Any:
    node = _resolved(node, root)
    if "anyOf" in node:
        for branch in node["anyOf"]:
            if _matches_selector(value, branch, root):
                return _restore(value, branch, root)
        return deepcopy(value)
    if isinstance(value, dict):
        result = deepcopy(value)
        for key, child in node.get("properties", {}).items():
            if key not in result:
                continue
            if result[key] is None and key not in node.get("required", []):
                result.pop(key)
            else:
                result[key] = _restore(result[key], child, root)
        return result
    if isinstance(value, list) and "items" in node:
        return [_restore(item, node["items"], root) for item in value]
    return deepcopy(value)


def _check_limits(schema: dict[str, Any]) -> None:
    properties = enum_values = string_size = 0
    pending = [(schema, 0)]
    while pending:
        node, depth = pending.pop()
        kind = node.get("type", [])
        if kind == "object" or isinstance(kind, list) and "object" in kind:
            depth += 1
        if depth > 10:
            raise _NotLossless("schema exceeds the strict nesting limit")
        props, definitions, enum = (
            node.get("properties", {}),
            node.get("$defs", {}),
            node.get("enum", []),
        )
        properties += len(props)
        enum_values += len(enum)
        string_size += sum(len(key) for key in (*props, *definitions))
        enum_strings = sum(len(item) for item in enum if isinstance(item, str))
        string_size += enum_strings
        if len(enum) > 250 and enum_strings > 15_000:
            raise _NotLossless("enum exceeds the strict string limit")
        pending.extend((child, depth) for child in props.values())
        pending.extend((child, depth) for child in definitions.values())
        pending.extend((child, depth) for child in node.get("anyOf", []))
        if "items" in node:
            pending.append((node["items"], depth))
    if properties > 5_000 or enum_values > 1_000 or string_size > 120_000:
        raise _NotLossless("schema exceeds strict size limits")


def _fine_tuned_unsupported(node: dict[str, Any]) -> bool:
    children = [
        *node.get("properties", {}).values(),
        *node.get("$defs", {}).values(),
        *node.get("anyOf", []),
    ]
    if "items" in node:
        children.append(node["items"])
    return bool(node.keys() & _FINE_TUNED_UNSUPPORTED) or any(
        _fine_tuned_unsupported(child) for child in children
    )


@dataclass(frozen=True)
class ToolSchemaProjection:
    parameters: dict[str, Any]
    strict: bool
    original: dict[str, Any]

    def restore_arguments(self, arguments: dict[str, Any]) -> dict[str, Any]:
        return (
            _restore(arguments, self.original, self.original)
            if self.strict
            else deepcopy(arguments)
        )


def project_tool_schema(
    parameters: dict[str, Any],
    strict: bool | None,
    *,
    fine_tuned: bool = False,
) -> ToolSchemaProjection:
    original = deepcopy(parameters)
    if strict is not False:
        try:
            if (
                parameters.get("type") != "object"
                or "anyOf" in parameters
                or "$ref" in parameters
            ):
                raise _NotLossless("tool root must be an object")
            projected, _ = _project(parameters, parameters, set())
            _check_limits(projected)
            if fine_tuned and _fine_tuned_unsupported(projected):
                raise _NotLossless(
                    "fine-tuned models cannot express these constraints in strict mode"
                )
            return ToolSchemaProjection(projected, True, original)
        except (_NotLossless, RecursionError, TypeError, ValueError):
            pass
    return ToolSchemaProjection(deepcopy(original), False, original)


def adapt_chat_parameters(
    payload: dict[str, Any],
    *,
    model: str,
    responses: bool,
    has_tools: bool,
    official_model_rules: bool = True,
) -> dict[str, Any]:
    result = dict(payload)
    family = reasoning_model_family(model) if official_model_rules else None
    reasoning = result.get("reasoning")
    if reasoning is not None and not isinstance(reasoning, dict):
        raise ValueError("OpenAI reasoning parameters must be an object")
    nested_effort = reasoning.get("effort") if isinstance(reasoning, dict) else None
    alias_effort = result.get("reasoning_effort")
    if (
        nested_effort is not None
        and alias_effort is not None
        and nested_effort != alias_effort
    ):
        raise ValueError(
            "Conflicting reasoning.effort and reasoning_effort parameters; keep one consistent effort in channel settings."
        )
    explicit_effort = nested_effort if nested_effort is not None else alias_effort
    if explicit_effort is not None:
        options = reasoning_effort_options(model) if official_model_rules else None
        if explicit_effort == "none" and family in {"gpt-6-astra", "gpt-6.1-sol"}:
            raise ValueError(
                "This OpenAI model does not support reasoning effort none; choose a supported effort such as low in channel settings."
            )
        if (
            not isinstance(explicit_effort, str)
            or options is not None
            and explicit_effort not in options
        ):
            raise ValueError(
                "This OpenAI model does not support the configured reasoning effort; choose a supported effort in channel settings."
            )
    if responses:
        result.pop("reasoning_effort", None)
        if explicit_effort is not None:
            reasoning = dict(result.get("reasoning") or {})
            reasoning["effort"] = explicit_effort
            result["reasoning"] = reasoning
    else:
        reasoning = result.pop("reasoning", None)
        if isinstance(reasoning, dict) and set(reasoning) - {"effort"}:
            raise ValueError(
                "Responses reasoning options cannot be used with Chat Completions. Select Responses as the API type in channel settings."
            )
        if explicit_effort is not None:
            result["reasoning_effort"] = explicit_effort
    if family is None:
        return result
    default_effort = "none" if family in {"gpt-5.1", "gpt-5.2"} else "medium"
    effort = explicit_effort if explicit_effort is not None else default_effort
    if not responses:
        if "max_tokens" in result:
            result.setdefault("max_completion_tokens", result.pop("max_tokens"))
    if (
        not responses
        and has_tools
        and (
            family in {"gpt-6-astra", "gpt-6.1-sol", "gpt-6.1-terra"}
            or family in {"gpt-6-sol", "gpt-6-luna"}
            and effort != "none"
        )
    ):
        raise ValueError(
            "This OpenAI model requires the Responses API for tool calling with this reasoning effort. "
            "Select Responses as the API type in channel settings."
        )
    if effort != "none":
        for key in ("temperature", "top_p", "top_logprobs"):
            result.pop(key, None)
        if not responses:
            result.pop("logprobs", None)
        elif isinstance(result.get("include"), list):
            result["include"] = [
                item
                for item in result["include"]
                if item != "message.output_text.logprobs"
            ]
    return result


def responses_replay_metadata(
    output: list[Any],
    *,
    base_url: str,
    model: str,
) -> dict[str, Any]:
    return {
        "endpoint": base_url.rstrip("/"),
        "model": model,
        "items": [deepcopy(item) for item in output if isinstance(item, dict)],
    }


def responses_replay_items(
    metadata: Any,
    *,
    base_url: str,
    model: str,
    call_id: str,
    name: str,
) -> list[dict[str, Any]]:
    if not isinstance(metadata, dict):
        return []
    if (
        metadata.get("endpoint") != base_url.rstrip("/")
        or metadata.get("model") != model
    ):
        return []
    items = metadata.get("items")
    if not isinstance(items, list) or not any(
        isinstance(item, dict)
        and item.get("type") == "function_call"
        and item.get("call_id") == call_id
        and item.get("name") == name
        for item in items
    ):
        return []
    # Replay only known input item types. Do not expose opaque contents as text.
    return [
        deepcopy(item)
        for item in items
        if isinstance(item, dict)
        and item.get("type") in {"reasoning", "function_call", "message"}
    ]


_MAX_BYTES = 32 * 1024 * 1024
_MAX_ITEMS = 128
_LIVE_CHARS = 32 * 1024
_LIVE_INTERVAL_NS = 50_000_000


def responses_reasoning(data):
    # The opaque encrypted text is returned verbatim only to the exact route.
    output = data.get("output", ())
    result = []
    for item in output:
        if (type(item) is dict and item.get("type") == "reasoning" and isinstance(item.get("encrypted_content"), str)
                and item["encrypted_content"] and isinstance(item.get("id"), str)):
            result.append({"type": "reasoning", "id": item["id"], "summary": [],
                           "encrypted_content": item["encrypted_content"]})
    return result


class InvalidStream(ValueError):
    pass


class StreamCapacityExceeded(InvalidStream):
    pass


def _message_text(item):
    return "".join(part.get("text", part.get("refusal", "")) for part in item.get("content", ())
                   if type(part) is dict and isinstance(part.get("text", part.get("refusal", "")), str))


ASSISTANT_MESSAGE_PHASES = ("commentary", "partial_answer", "final_answer")


def _channel(item):
    phase = item.get("phase")
    return {"channel": phase} if phase in ASSISTANT_MESSAGE_PHASES else {}


def responses_items(data: dict, *, mark_invalid_assistant: bool = False) -> list[dict]:
    result = []
    output = data.get("output", [])
    if type(output) is not list or len(output) > _MAX_ITEMS:
        raise InvalidStream("invalid Responses items")
    for index, item in enumerate(output):
        if type(item) is not dict:
            continue
        if item.get("type") == "message":
            text = _message_text(item)
            invalid = mark_invalid_assistant and (item.get("role") not in (None, "assistant")
                       or item.get("status") not in (None, "completed"))
            result.append({"index": index, "item_type": "assistant_message", "text": text, **_channel(item),
                           **({"invalid_assistant": True} if invalid else {})})
        elif item.get("type") == "reasoning":
            # Only an explicitly provider-disclosed summary is safe to project.
            parts = item.get("summary", ())
            text = "".join(part["text"] for part in parts if type(part) is dict
                           and part.get("type") == "summary_text" and type(part.get("text")) is str)
            result.append({"index": index, "item_type": "reasoning", **({"text": text} if text else {})})
    return result


class ResponsesStream:
    def __init__(self, *, emit=None, report_usage=None, item_added=None, item_completed=None, emit_public_text=None,
                 observe_tool_arguments=None):
        self.emit = emit
        self.report_usage = report_usage
        self.item_added = item_added
        self.item_completed = item_completed
        self.emit_public_text = emit_public_text
        self.observe_tool_arguments = observe_tool_arguments
        self.response = None
        self.items = {}
        self.live = {}
        self.bytes = 0
        self.lines = []
        self.frame_bytes = 0
        self.first_ns = None
        self.last_ns = None
        self.last_emit_ns = None
        self.live_function_count = 0

    @staticmethod
    def iter_lines(chunks, *, allow_unterminated=False):
        """Bound the decompressed stream before an unterminated line allocates."""
        pending = bytearray()
        total = 0
        for chunk in chunks:
            total += len(chunk)
            if total > _MAX_BYTES:
                raise StreamCapacityExceeded("Responses event stream too large")
            start = 0
            while (end := chunk.find(b"\n", start)) >= 0:
                pending.extend(chunk[start:end])
                try:
                    yield pending.rstrip(b"\r").decode("utf-8", "strict")
                except UnicodeError:
                    raise InvalidStream("Responses stream is not UTF-8") from None
                pending.clear()
                start = end + 1
            pending.extend(chunk[start:])
        if pending and allow_unterminated:
            try:
                yield pending.decode("utf-8", "strict")
            except UnicodeError:
                raise InvalidStream("provider stream is not UTF-8") from None
        elif pending:
            raise InvalidStream("unterminated Responses event")

    def feed(self, line: str) -> None:
        if not line:
            if self.lines:
                try:
                    event = json.loads("\n".join(self.lines), parse_constant=lambda _: self._invalid())
                except (ValueError, RecursionError):
                    raise InvalidStream("invalid Responses event") from None
                self.lines.clear()
                self.frame_bytes = 0
                self._event(event)
            return
        field, _, value = line.partition(":")
        size = len(line.encode("utf-8")) + 1
        self.bytes += size
        self.frame_bytes += size
        if self.bytes > _MAX_BYTES or self.frame_bytes > _MAX_BYTES:
            raise StreamCapacityExceeded("Responses event stream too large")
        if field == "data":
            self.lines.append(value.removeprefix(" "))

    @staticmethod
    def _invalid():
        raise InvalidStream("nonfinite Responses number")

    @staticmethod
    def _observe_phase(expected, item):
        phase = _channel(item).get("channel")
        if phase is not None:
            if expected.get("channel", phase) != phase:
                raise InvalidStream("Responses item changed explicit phase")
            expected["channel"] = phase

    def _event(self, event):
        if type(event) is not dict:
            raise InvalidStream("invalid Responses event")
        kind = event.get("type")
        if kind == "error":
            raise InvalidStream("Responses stream reported an error")
        if self.response is not None:
            raise InvalidStream("event after terminal Responses event")
        if kind in ("response.completed", "response.incomplete", "response.failed"):
            response = event.get("response")
            if type(response) is not dict or response.get("status") != kind.split(".")[1]:
                raise InvalidStream("invalid terminal Responses event")
            self.response = response
            if self.report_usage is not None and isinstance(response.get("usage"), dict):
                self.report_usage(response["usage"])
            return
        if kind == "response.output_item.added":
            index, item = event.get("output_index"), event.get("item")
            if (type(index) is not int or not 0 <= index < _MAX_ITEMS or index in self.items or type(item) is not dict):
                raise InvalidStream("invalid Responses item identity")
            if not isinstance(item.get("id"), str) or not 0 < len(item["id"]) <= 256:
                raise InvalidStream("invalid Responses item id")
            if self.item_completed is not None and any(row["id"] == item["id"] for row in self.items.values()):
                raise InvalidStream("repeated Responses item id")
            self.items[index] = {"type": item.get("type"), "id": item.get("id"), **_channel(item)}
            if self.observe_tool_arguments is not None and item.get("type") == "function_call":
                self.live_function_count += 1
                if (self.live_function_count == 1 and isinstance(item.get("name"), str)
                        and isinstance(item.get("call_id"), str) and item["call_id"] and item.get("arguments") in (None, "")):
                    self.items[index]["live_function_name"] = item["name"]
            if self.emit_public_text is not None:
                self.items[index]["public_text"] = (
                    item.get("type") == "message" and item.get("role") == "assistant"
                    and item.get("phase") in (None, "partial_answer", "final_answer")
                )
            if self.first_ns is None and item.get("type") in ("message", "reasoning", "function_call"):
                self.first_ns = monotonic_ns()
            if self.item_added is not None and item.get("type") in ("message", "reasoning"):
                self.item_added(index, {"item_type": "assistant_message" if item["type"] == "message" else "reasoning",
                                        **(_channel(item) if item["type"] == "message" else {})})
            return
        if kind == "response.output_item.done":
            index, item = event.get("output_index"), event.get("item")
            expected = self.items.get(index) if type(index) is int else None
            if (expected is None or type(item) is not dict or expected["id"] != item.get("id")
                    or expected["type"] != item.get("type")):
                raise InvalidStream("completed Responses item changed identity")
            if self.observe_tool_arguments is not None:
                expected.pop("live_function_name", None)
            if self.item_completed is not None and expected["type"] == "message":
                if expected.get("done"):
                    raise InvalidStream("repeated completed Responses item")
                expected["done"] = True
                self._observe_phase(expected, item)
                if (expected.get("channel") == "commentary" and item.get("role") == "assistant"
                        and item.get("status") in (None, "completed") and (body := _message_text(item))):
                    expected["completed_text_sha256"] = sha256(body.encode()).digest()
                    self.item_completed(index, {"item_type": "assistant_message", "channel": "commentary", "text": body})
            return
        if kind == "response.function_call_arguments.done" and self.observe_tool_arguments is not None:
            index = event.get("output_index")
            item = self.items.get(index) if type(index) is int else None
            if item is not None and item["id"] == event.get("item_id"):
                item.pop("live_function_name", None)
            return
        if kind not in ("response.output_text.delta", "response.refusal.delta", "response.function_call_arguments.delta",
                        "response.reasoning_summary_text.delta", "response.reasoning_text.delta"):
            return
        index, delta = event.get("output_index"), event.get("delta")
        item = self.items.get(index) if type(index) is int else None
        if item is None or item["id"] != event.get("item_id") or type(delta) is not str:
            raise InvalidStream("Responses delta has no exact output item")
        if item.get("done"):
            raise InvalidStream("Responses delta followed item completion")
        if not delta:
            return
        self.last_ns = monotonic_ns()
        if (self.observe_tool_arguments is not None and self.live_function_count == 1
                and kind == "response.function_call_arguments.delta"
                and (name := item.get("live_function_name"))):
            first = not item.get("live_function_started")
            item["live_function_started"] = True
            self.observe_tool_arguments(index, name, delta, first=first)
        if (self.emit_public_text is not None and item.get("public_text")
                and kind in ("response.output_text.delta", "response.refusal.delta")
                and type(part := event.get("content_index", 0)) is int and part == 0):
            self.emit_public_text(index, delta)
        if self.emit is None or item["type"] != "message" or kind not in ("response.output_text.delta", "response.refusal.delta"):
            return
        if index not in self.live and len(self.live) >= 8:
            return
        old = self.live.get(index, "")
        if len(old) >= _LIVE_CHARS:
            return
        self.live[index] = old + delta[:_LIVE_CHARS - len(old)]
        if old and self.last_emit_ns is not None and self.last_ns - self.last_emit_ns < _LIVE_INTERVAL_NS:
            return
        self.last_emit_ns = self.last_ns
        self.emit({key: {"item_type": "assistant_message", "text": text,
                         **({"channel": self.items[key]["channel"]} if "channel" in self.items[key] else {})}
                   for key, text in self.live.items()})

    def finish(self) -> dict:
        if self.response is None or self.lines:
            raise InvalidStream("Responses stream has no terminal response")
        output = self.response.get("output", [])
        if type(output) is not list or len(output) > _MAX_ITEMS:
            raise InvalidStream("invalid terminal Responses items")
        if self.item_completed is not None:
            ids = [row["id"] for row in output if type(row) is dict and isinstance(row.get("id"), str)]
            if len(ids) != len(set(ids)):
                raise InvalidStream("repeated terminal Responses item id")
        for index, item in self.items.items():
            if (index >= len(output) or type(output[index]) is not dict or output[index].get("id") != item["id"]
                    or output[index].get("type") != item["type"]):
                raise InvalidStream("terminal Responses item changed identity")
            if self.item_completed is not None and item["type"] == "message":
                terminal = output[index]
                self._observe_phase(item, terminal)
                if (digest := item.get("completed_text_sha256")) is not None and (
                        terminal.get("role") != "assistant" or terminal.get("status") not in (None, "completed")
                        or sha256(_message_text(terminal).encode()).digest() != digest):
                    raise InvalidStream("terminal Responses item changed completed commentary")
                if "channel" in item and not _channel(terminal):
                    output[index] = {**terminal, "phase": item["channel"]}
        return self.response

    def timings(self, started: int, elapsed: int) -> dict:
        first = self.first_ns
        return {"elapsed_ms": elapsed, "first_token_ms": None if first is None else (first - started) // 1_000_000,
                # Transport events do not delimit provider decoding time.
                "decode_ms": None}


class ChatStream(ResponsesStream):
    """Normalize true Chat Completions SSE without publishing reasoning text."""

    def __init__(self, *, emit=None, report_usage=None, item_added=None, emit_public_text=None,
                 observe_tool_arguments=None):
        super().__init__(emit=emit, report_usage=report_usage, item_added=item_added, emit_public_text=emit_public_text,
                         observe_tool_arguments=observe_tool_arguments)
        self.text = []
        self.reasoning = []
        self.calls = {}
        self.usage = None
        self.finish_reason = None
        self.done = False
        self.response_id = None
        self.public_text = True

    def feed(self, line):
        if not line and self.lines == ["[DONE]"]:
            self.lines.clear()
            self.frame_bytes = 0
            if self.done or self.finish_reason is None:
                raise InvalidStream("premature terminal Chat event")
            self.done = True
            if self.report_usage is not None and self.usage is not None:
                self.report_usage(self.usage)
            return
        super().feed(line)

    def _record_progress(self):
        self.last_ns = monotonic_ns()
        if self.first_ns is None:
            self.first_ns = self.last_ns

    def _event(self, event):
        if self.done or type(event) is not dict or event.get("error"):
            raise InvalidStream("invalid Chat event")
        identity = event.get("id")
        if isinstance(identity, str):
            if self.response_id is not None and identity != self.response_id:
                raise InvalidStream("Chat response changed identity")
            self.response_id = identity
        usage = event.get("usage")
        if isinstance(usage, dict):
            self.usage = usage
        choices = event.get("choices")
        if not choices:
            if self.report_usage is not None and self.finish_reason is not None and isinstance(usage, dict):
                self.report_usage(usage)
            return
        if type(choices) is not list or len(choices) != 1 or type(choices[0]) is not dict:
            raise InvalidStream("ambiguous Chat choices")
        choice = choices[0]
        delta = choice.get("delta")
        if choice.get("index", 0) != 0 or type(delta) is not dict or self.finish_reason is not None:
            raise InvalidStream("invalid Chat choice")
        text = delta.get("content")
        thought = delta.get("reasoning_content")
        calls = delta.get("tool_calls")
        if self.emit_public_text is not None and (calls or delta.get("role") not in (None, "assistant")):
            self.public_text = False
        progress = bool(isinstance(text, str) and text or isinstance(thought, str) and thought)
        if progress:
            self._record_progress()
        if isinstance(thought, str) and thought:
            if not self.reasoning and self.item_added is not None:
                self.item_added(1, {"item_type": "reasoning"})
            self.reasoning.append(thought)
        if isinstance(text, str) and text:
            if not self.text and self.item_added is not None:
                self.item_added(0, {"item_type": "assistant_message"})
            self.text.append(text)
            if self.emit_public_text is not None and self.public_text:
                self.emit_public_text(0, text)
            previous = self.live.get(0, "")
            if self.emit is not None and len(previous) < _LIVE_CHARS:
                self.live[0] = previous + text[:_LIVE_CHARS - len(previous)]
                if self.last_emit_ns is None or self.last_ns - self.last_emit_ns >= _LIVE_INTERVAL_NS:
                    self.last_emit_ns = self.last_ns
                    self.emit({0: {"item_type": "assistant_message", "text": self.live[0]}})
        if calls is not None:
            if type(calls) is not list:
                raise InvalidStream("invalid Chat tool delta")
            tool_progress = False
            tool_fragments = [] if self.observe_tool_arguments is not None else None
            for call in calls:
                if type(call) is not dict or type(call.get("index")) is not int or not 0 <= call["index"] < 32:
                    raise InvalidStream("invalid Chat tool index")
                item = self.calls.setdefault(call["index"], {"id": None, "type": "function",
                                                              "function": {"name": "", "arguments": ""}})
                if "id" in call:
                    if not isinstance(call["id"], str) or item["id"] not in (None, call["id"]):
                        raise InvalidStream("Chat tool id changed")
                    tool_progress = tool_progress or bool(call["id"] and item["id"] is None)
                    item["id"] = call["id"]
                function = call.get("function", {})
                if call.get("type", "function") != "function" or type(function) is not dict:
                    raise InvalidStream("invalid Chat function delta")
                first = tool_fragments is not None and not item["function"]["arguments"]
                for key in ("name", "arguments"):
                    if key not in function:
                        continue
                    fragment = function[key]
                    if type(fragment) is not str or len(item["function"][key]) + len(fragment) > 64 * 1024:
                        raise InvalidStream("invalid or oversized Chat function delta")
                    item["function"][key] += fragment
                    tool_progress = tool_progress or bool(fragment)
                if tool_fragments is not None and item["id"] and (part := function.get("arguments")):
                    tool_fragments.append((call["index"], item["function"]["name"], part, first))
            if tool_progress and not progress:
                self._record_progress()
            if tool_fragments and len(self.calls) == 1:
                for index, name, part, first in tool_fragments:
                    self.observe_tool_arguments(index, name, part, first=first)
        finish_reason = choice.get("finish_reason")
        if finish_reason is not None:
            if not isinstance(finish_reason, str):
                raise InvalidStream("invalid Chat finish reason")
            self.finish_reason = finish_reason
            if self.report_usage is not None and isinstance(usage, dict):
                self.report_usage(usage)

    def finish(self):
        if not self.done or self.lines:
            raise InvalidStream("Chat stream has no terminal event")
        calls = [self.calls[index] for index in sorted(self.calls)]
        identified = [item for item in calls if item["id"] and item["function"]["name"]]
        if self.finish_reason in ("length", "content_filter"):
            calls = identified
        elif calls and (self.finish_reason != "tool_calls" or len(identified) != len(calls)):
            raise InvalidStream("Chat tool call did not complete")
        message = {"content": "".join(self.text),
                   "reasoning_content": "".join(self.reasoning),
                   "tool_calls": calls}
        return {"id": self.response_id, "usage": self.usage,
                "choices": [{"message": message, "finish_reason": self.finish_reason}]}
