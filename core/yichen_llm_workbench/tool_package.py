"""Tool package protocol for modules and components that send their own tools."""

from __future__ import annotations

from collections.abc import Mapping, Sequence
import hashlib
import json
import math
import re
from typing import Any

from jsonschema import Draft202012Validator
from pydantic import BaseModel, ConfigDict, Field, StrictBool, model_validator

from .contracts import CONTROLLED_CAPABILITIES


TOOL_PACKAGE_CONTROLLED_CAPABILITIES = frozenset(
    (*CONTROLLED_CAPABILITIES, "browser_automation")
)


class ToolArgumentValidationError(ValueError):
    """Structured schema failure safe to summarize without argument values."""

    def __init__(
        self,
        message: str,
        *,
        reason_code: str,
        schema_path: str,
        validator: str,
        instance_path: str,
        expected_rule: str,
        actual_type: str,
    ) -> None:
        super().__init__(message)
        self.reason_code = reason_code
        self.schema_path = schema_path
        self.validator = validator
        self.instance_path = instance_path
        self.expected_rule = expected_rule
        self.actual_type = actual_type

TOOL_PACKAGE_SCHEMA_ID = "yichen.llm_workbench.tool_package.v1"
TOOL_PACKAGE_SCHEMA_VERSION = 1

MAX_PACKAGES_PER_REQUEST = 16
MAX_TOOLS_PER_PACKAGE = 64
MAX_PACKAGE_MANIFEST_BYTES = 262_144
MAX_TOOL_SCHEMA_BYTES = 65_536
MAX_HANDLER_REF_CHARS = 256
MAX_HOST_OPERATION_CHARS = 128
MAX_TOOL_DESCRIPTION_CHARS = 2_048
MAX_PLANNING_HINT_CHARS = 4_096
MAX_ACTIVATION_INSTRUCTION_CHARS = 4_096
MAX_COMPLETION_POINTER_CHARS = 1_024
MAX_COMPLETION_POINTER_DEPTH = 32
MAX_COMPLETION_POINTER_TOKEN_CHARS = 256
MAX_COMPLETION_EQUALS_BYTES = 1_024

TOOL_PACKAGE_ID_PATTERN = r"^[a-z][a-z0-9_.-]{0,127}$"
TOOL_PACKAGE_HANDLER_PATTERN = r"^[a-z][a-z0-9_.-]{0,255}$"
SHA256_PATTERN = r"^[0-9a-f]{64}$"


class ToolPackageRef(BaseModel):
    model_config = ConfigDict(extra="forbid")

    package_id: str = Field(min_length=1, max_length=128, pattern=TOOL_PACKAGE_ID_PATTERN)
    package_version: int = Field(ge=1)
    package_digest: str = Field(min_length=64, max_length=64, pattern=SHA256_PATTERN)


class ToolPackageCompletionPredicate(BaseModel):
    """Bounded, declarative business-result completion condition."""

    model_config = ConfigDict(extra="forbid")

    result_json_pointer: str = Field(max_length=MAX_COMPLETION_POINTER_CHARS)
    equals: Any

    @model_validator(mode="after")
    def validate_predicate(self) -> "ToolPackageCompletionPredicate":
        _validate_result_json_pointer(self.result_json_pointer)
        _validate_completion_scalar(self.equals)
        return self


class ToolPackageTool(BaseModel):
    model_config = ConfigDict(extra="forbid")

    name: str = Field(min_length=1, max_length=128, pattern=TOOL_PACKAGE_ID_PATTERN)
    version: str = Field(min_length=1, max_length=64)
    description: str = Field(
        min_length=1,
        max_length=MAX_TOOL_DESCRIPTION_CHARS,
    )
    argument_schema: dict[str, Any] = Field(default_factory=dict)
    handler_ref: str = Field(
        min_length=1,
        max_length=MAX_HANDLER_REF_CHARS,
        pattern=TOOL_PACKAGE_HANDLER_PATTERN,
    )
    host_operation: str | None = Field(
        default=None,
        max_length=MAX_HOST_OPERATION_CHARS,
        pattern=TOOL_PACKAGE_HANDLER_PATTERN,
    )
    max_calls_per_step: int = Field(ge=1, le=128)
    timeout_ms: int = Field(ge=1, le=3_600_000)
    max_result_bytes: int = Field(ge=1_024, le=1_048_576)
    required_capabilities: list[str] = Field(default_factory=list, max_length=64)
    exposure_scope: str | None = Field(
        default=None,
        min_length=1,
        max_length=128,
        pattern=TOOL_PACKAGE_ID_PATTERN,
    )
    exposure_planning_hint: str | None = Field(
        default=None,
        max_length=MAX_PLANNING_HINT_CHARS,
    )
    activation_instruction: str | None = Field(
        default=None,
        max_length=MAX_ACTIVATION_INSTRUCTION_CHARS,
    )
    completes_run_on_success: StrictBool = False
    completes_run_on_success_when: ToolPackageCompletionPredicate | None = None

    @model_validator(mode="after")
    def validate_tool(self) -> "ToolPackageTool":
        try:
            Draft202012Validator.check_schema(self.argument_schema)
        except Exception as error:
            raise ValueError(
                f"tool package tool {self.name} has an invalid argument schema"
            ) from error
        encoded = json.dumps(
            self.argument_schema,
            ensure_ascii=True,
            sort_keys=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
        if len(encoded) > MAX_TOOL_SCHEMA_BYTES:
            raise ValueError(f"tool package tool {self.name} schema is too large")
        normalized = sorted(set(self.required_capabilities))
        if normalized != self.required_capabilities:
            raise ValueError(f"tool package tool {self.name} capabilities must be sorted and unique")
        for capability in self.required_capabilities:
            if capability not in TOOL_PACKAGE_CONTROLLED_CAPABILITIES:
                raise ValueError(
                    f"tool package tool {self.name} declares an unknown capability"
                )
        if (
            self.completes_run_on_success
            and self.completes_run_on_success_when is not None
        ):
            raise ValueError(
                f"tool package tool {self.name} completion declarations are mutually exclusive"
            )
        return self


class ToolPackageManifest(BaseModel):
    model_config = ConfigDict(extra="forbid")

    schema_id: str = Field(default=TOOL_PACKAGE_SCHEMA_ID)
    schema_version: int = Field(default=TOOL_PACKAGE_SCHEMA_VERSION)
    package_id: str = Field(min_length=1, max_length=128, pattern=TOOL_PACKAGE_ID_PATTERN)
    package_version: int = Field(ge=1)
    package_digest: str = Field(min_length=64, max_length=64, pattern=SHA256_PATTERN)
    owner_module: str = Field(min_length=1, max_length=128, pattern=TOOL_PACKAGE_ID_PATTERN)
    tools: list[ToolPackageTool] = Field(
        min_length=1,
        max_length=MAX_TOOLS_PER_PACKAGE,
    )

    @model_validator(mode="after")
    def validate_manifest(self) -> "ToolPackageManifest":
        names = [tool.name for tool in self.tools]
        if len(names) != len(set(names)):
            raise ValueError("tool package tools must have unique names")
        handler_refs = [tool.handler_ref for tool in self.tools]
        if len(handler_refs) != len(set(handler_refs)):
            raise ValueError("tool package handler references must be unique")
        encoded = tool_package_manifest_bytes(self)
        if len(encoded) > MAX_PACKAGE_MANIFEST_BYTES:
            raise ValueError("tool package manifest is too large")
        digest = hashlib.sha256(encoded).hexdigest()
        if digest != self.package_digest:
            raise ValueError("tool package digest does not match its manifest")
        return self


def tool_package_manifest_bytes(manifest: ToolPackageManifest) -> bytes:
    return json.dumps(
        {
            "schema_id": manifest.schema_id,
            "schema_version": manifest.schema_version,
            "package_id": manifest.package_id,
            "package_version": manifest.package_version,
            "owner_module": manifest.owner_module,
            "tools": [
                tool.model_dump(
                    mode="json",
                    exclude={
                        "argument_schema",
                        "completes_run_on_success",
                        "completes_run_on_success_when",
                    },
                )
                | {"argument_schema": tool.argument_schema}
                | (
                    {"completes_run_on_success": True}
                    if tool.completes_run_on_success
                    else {}
                )
                | (
                    {
                        "completes_run_on_success_when": (
                            tool.completes_run_on_success_when.model_dump(mode="json")
                        )
                    }
                    if tool.completes_run_on_success_when is not None
                    else {}
                )
                for tool in manifest.tools
            ],
        },
        ensure_ascii=True,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")


def tool_package_digest(manifest: ToolPackageManifest) -> str:
    return hashlib.sha256(tool_package_manifest_bytes(manifest)).hexdigest()


def package_tool_declares_run_completion(tool: ToolPackageTool) -> bool:
    return (
        tool.completes_run_on_success
        or tool.completes_run_on_success_when is not None
    )


def package_tool_completion_satisfied(
    tool: ToolPackageTool,
    host_result: Any,
) -> bool:
    """Evaluate completion only against the successful host's business result.

    Transport/tool status remains the caller's responsibility. This helper never
    looks at model arguments and fails closed for a missing path or type mismatch.
    """

    if tool.completes_run_on_success:
        return True
    predicate = tool.completes_run_on_success_when
    if predicate is None:
        return False
    found, actual = _resolve_result_json_pointer(
        host_result,
        predicate.result_json_pointer,
    )
    return found and _json_scalar_equal(actual, predicate.equals)


def _validate_result_json_pointer(pointer: str) -> None:
    if pointer and not pointer.startswith("/"):
        raise ValueError("completion result_json_pointer must be an RFC 6901 pointer")
    tokens = pointer.split("/")[1:] if pointer else []
    if len(tokens) > MAX_COMPLETION_POINTER_DEPTH:
        raise ValueError("completion result_json_pointer exceeds the depth budget")
    for token in tokens:
        if len(token) > MAX_COMPLETION_POINTER_TOKEN_CHARS:
            raise ValueError("completion result_json_pointer token is too long")
        index = 0
        while index < len(token):
            if token[index] != "~":
                index += 1
                continue
            if index + 1 >= len(token) or token[index + 1] not in {"0", "1"}:
                raise ValueError(
                    "completion result_json_pointer contains an invalid RFC 6901 escape"
                )
            index += 2


def _validate_completion_scalar(value: Any) -> None:
    if not (
        value is None
        or isinstance(value, (bool, int, float, str))
    ):
        raise ValueError("completion equals must be a JSON scalar")
    if isinstance(value, float) and not math.isfinite(value):
        raise ValueError("completion equals number must be finite")
    try:
        encoded = json.dumps(
            value,
            ensure_ascii=True,
            separators=(",", ":"),
            allow_nan=False,
        ).encode("utf-8")
    except (TypeError, ValueError) as error:
        raise ValueError("completion equals must be a JSON scalar") from error
    if len(encoded) > MAX_COMPLETION_EQUALS_BYTES:
        raise ValueError("completion equals exceeds the byte budget")


def _resolve_result_json_pointer(value: Any, pointer: str) -> tuple[bool, Any]:
    current = value
    for encoded_token in pointer.split("/")[1:] if pointer else ():
        token = encoded_token.replace("~1", "/").replace("~0", "~")
        if isinstance(current, dict):
            if token not in current:
                return False, None
            current = current[token]
            continue
        if isinstance(current, list):
            if not re.fullmatch(r"0|[1-9][0-9]*", token):
                return False, None
            index = int(token)
            if index >= len(current):
                return False, None
            current = current[index]
            continue
        return False, None
    return True, current


def _json_scalar_equal(actual: Any, expected: Any) -> bool:
    if expected is None or isinstance(expected, (bool, str)):
        return type(actual) is type(expected) and actual == expected
    if isinstance(expected, (int, float)) and not isinstance(expected, bool):
        return (
            isinstance(actual, (int, float))
            and not isinstance(actual, bool)
            and (not isinstance(actual, float) or math.isfinite(actual))
            and actual == expected
        )
    return False


def validate_package_tool_arguments(
    tool: ToolPackageTool,
    arguments: Any,
) -> Any:
    normalized = _plain_json_schema_instance(arguments)
    validator = Draft202012Validator(tool.argument_schema)
    errors = sorted(
        validator.iter_errors(normalized), key=lambda error: list(error.path)
    )
    if errors:
        detail, leaf, instance_path, expected_rule, actual_type = (
            _validation_error_detail(errors)
        )
        validator_name = _normalized_validator_name(leaf.validator)
        raise ToolArgumentValidationError(
            f"tool package tool {tool.name} arguments are invalid: "
            f"{detail}",
            reason_code=f"schema.{validator_name}",
            schema_path=_json_pointer(leaf.absolute_schema_path),
            validator=validator_name,
            instance_path=instance_path,
            expected_rule=expected_rule,
            actual_type=actual_type,
        )
    return normalized


def _plain_json_schema_instance(value: Any) -> Any:
    """Thaw immutable JSON views before passing them to ``jsonschema``.

    Task contracts intentionally freeze nested mappings and sequences. They are
    still JSON objects and arrays, so package schemas must not reject them only
    because their concrete Python containers are read-only wrappers.
    """

    if isinstance(value, Mapping):
        return {key: _plain_json_schema_instance(item) for key, item in value.items()}
    if isinstance(value, Sequence) and not isinstance(
        value, (str, bytes, bytearray)
    ):
        return [_plain_json_schema_instance(item) for item in value]
    return value


def _validation_error_detail(
    errors: list[Any],
) -> tuple[str, Any, str, str, str]:
    """Return the most specific actionable validation error instead of a
    whole-instance oneOf summary that can be huge and truncated."""
    leaves: list[tuple[Any, list[Any]]] = []

    def walk(error: Any, prefix: list[Any]) -> None:
        path = [*prefix, *error.path]
        if error.context:
            children = _matching_discriminator_context(error)
            if not children:
                children = _matching_instance_type_context(error)
            if not children and _union_declared_types(error):
                leaves.append((error, path))
                return
            children = children or error.context
            for child in children:
                walk(child, path)
        else:
            leaves.append((error, path))

    for error in errors:
        walk(error, [])
    if not leaves:
        leaves.append((errors[0], list(errors[0].path)))
    deepest = max(len(path) for _, path in leaves)
    leaf, path = next(
        (item, item_path)
        for item, item_path in leaves
        if len(item_path) == deepest
    )
    path_text = "$." + ".".join(str(part) for part in path) if path else "$"
    expected_rule = _expected_validation_rule(leaf)
    actual_type = _json_instance_type(leaf.instance)
    return (
        f"{expected_rule} (path: {path_text}; actual type: {actual_type})",
        leaf,
        path_text,
        expected_rule,
        actual_type,
    )


def _matching_discriminator_context(error: Any) -> list[Any]:
    """Select the matching kind branch before ranking nested union errors."""
    if error.validator not in {"oneOf", "anyOf"} or not isinstance(error.instance, dict):
        return []
    discriminator = error.instance.get("kind")
    branches = error.validator_value
    if not isinstance(discriminator, str) or not isinstance(branches, list):
        return []

    matching_indexes = [
        index
        for index, branch in enumerate(branches)
        if isinstance(branch, dict)
        and isinstance(branch.get("properties"), dict)
        and isinstance(branch["properties"].get("kind"), dict)
        and branch["properties"]["kind"].get("const") == discriminator
    ]
    if len(matching_indexes) != 1:
        return []
    matching_index = matching_indexes[0]
    return [
        child
        for child in error.context
        if list(child.schema_path)[:1] == [matching_index]
    ]


def _matching_instance_type_context(error: Any) -> list[Any]:
    """Prefer the union branch matching the instance JSON type.

    jsonschema orders union errors by schema declaration. Without this filter,
    an empty array can be reported against an earlier ``null`` branch instead
    of the matching array branch's actionable ``minItems`` rule.
    """
    if error.validator not in {"oneOf", "anyOf"}:
        return []
    branches = error.validator_value
    if not isinstance(branches, list):
        return []
    matching_indexes = [
        index
        for index, branch in enumerate(branches)
        if _schema_type_matches_instance(branch, error.instance)
    ]
    if not matching_indexes:
        return []
    return [
        child
        for child in error.context
        if list(child.schema_path)[:1]
        and list(child.schema_path)[0] in matching_indexes
    ]


def _schema_type_matches_instance(schema: Any, instance: Any) -> bool:
    if not isinstance(schema, dict) or "type" not in schema:
        return False
    declared = schema["type"]
    candidates = declared if isinstance(declared, list) else [declared]
    return any(_json_type_matches(value, instance) for value in candidates)


def _json_type_matches(declared: Any, instance: Any) -> bool:
    if declared == "null":
        return instance is None
    if declared == "boolean":
        return isinstance(instance, bool)
    if declared == "integer":
        return isinstance(instance, int) and not isinstance(instance, bool)
    if declared == "number":
        return (
            isinstance(instance, (int, float))
            and not isinstance(instance, bool)
        )
    if declared == "string":
        return isinstance(instance, str)
    if declared == "array":
        return isinstance(instance, list)
    if declared == "object":
        return isinstance(instance, dict)
    return False


def _union_declared_types(error: Any) -> tuple[str, ...]:
    if error.validator not in {"oneOf", "anyOf"}:
        return ()
    branches = error.validator_value
    if not isinstance(branches, list):
        return ()
    result: list[str] = []
    for branch in branches:
        if not isinstance(branch, dict) or "type" not in branch:
            return ()
        declared = branch["type"]
        values = declared if isinstance(declared, list) else [declared]
        if any(not isinstance(value, str) for value in values):
            return ()
        for value in values:
            if value not in result:
                result.append(value)
    return tuple(result)


def _expected_validation_rule(error: Any) -> str:
    validator = str(error.validator)
    value = error.validator_value
    if validator == "type":
        declared = value if isinstance(value, list) else [value]
        labels = [_json_type_label(item) for item in declared]
        return "must be " + _joined_expectations(labels)
    if validator in {"oneOf", "anyOf"}:
        labels = [_json_type_label(item) for item in _union_declared_types(error)]
        return (
            "must be " + _joined_expectations(labels)
            if labels
            else "must match one declared schema alternative"
        )
    if validator == "required" and isinstance(error.instance, dict):
        required = value if isinstance(value, list) else []
        missing = next(
            (item for item in required if isinstance(item, str) and item not in error.instance),
            None,
        )
        if missing is not None:
            return f"'{missing[:256]}' is a required property"
    if validator == "minItems" and isinstance(value, int):
        return f"array must contain at least {value} item(s)"
    if validator == "maxItems" and isinstance(value, int):
        return f"array must contain at most {value} item(s)"
    if validator == "uniqueItems":
        return "array items must be unique"
    if validator == "minLength" and isinstance(value, int):
        return f"string must contain at least {value} character(s)"
    if validator == "maxLength" and isinstance(value, int):
        return f"string must contain at most {value} character(s)"
    if validator == "pattern":
        return "string must match the declared pattern"
    if validator == "minimum":
        return "number must be at least the declared minimum"
    if validator == "maximum":
        return "number must be at most the declared maximum"
    if validator == "exclusiveMinimum":
        return "number must be greater than the declared minimum"
    if validator == "exclusiveMaximum":
        return "number must be less than the declared maximum"
    if validator == "enum":
        return "must equal one of the declared enum values"
    if validator == "const":
        return "must equal the declared constant"
    if validator == "additionalProperties":
        return "object must not contain undeclared properties"
    return "must satisfy the declared schema rule"


def _json_type_label(value: Any) -> str:
    labels = {
        "null": "JSON null",
        "boolean": "a boolean",
        "integer": "an integer",
        "number": "a number",
        "string": "a string",
        "array": "an array",
        "object": "an object",
    }
    return labels.get(value, "the declared JSON type")


def _joined_expectations(values: list[str]) -> str:
    if not values:
        return "the declared JSON type"
    if len(values) == 1:
        return values[0]
    return ", ".join(values[:-1]) + " or " + values[-1]


def _json_instance_type(value: Any) -> str:
    if value is None:
        return "null"
    if isinstance(value, bool):
        return "boolean"
    if isinstance(value, int):
        return "integer"
    if isinstance(value, float):
        return "number"
    if isinstance(value, str):
        return "string"
    if isinstance(value, list):
        return "array"
    if isinstance(value, dict):
        return "object"
    return "unknown"


def _normalized_validator_name(value: Any) -> str:
    normalized = re.sub(r"(?<!^)(?=[A-Z])", "_", str(value)).lower()
    normalized = re.sub(r"[^a-z0-9_]+", "_", normalized).strip("_")
    return normalized[:64] or "unknown"


def _json_pointer(path: Any) -> str:
    parts = [
        str(part).replace("~", "~0").replace("/", "~1")
        for part in path
    ]
    return "$" + "".join(f"/{part}" for part in parts)[:1_023]


def adapt_manifest_to_v2_descriptors(
    manifest: ToolPackageManifest,
    management_binding: Any,
) -> tuple[Any, ...]:
    """Compatibility entrance only; v1 manifest semantics stay unchanged."""

    from .v2.tools.package_adapter import ToolPackageDescriptorAdapter

    return ToolPackageDescriptorAdapter().adapt(manifest, management_binding)
