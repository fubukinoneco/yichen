"""Pure OpenAI wire conversions, independent of either execution subsystem."""

from __future__ import annotations

from copy import deepcopy
from dataclasses import dataclass
from itertools import combinations
import json
import re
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
