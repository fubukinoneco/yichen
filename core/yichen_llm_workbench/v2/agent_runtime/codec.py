"""Normalize provider text or one completely decoded tool proposal per step."""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass

from ..contracts import _thaw_json_containers
from ..prompting import AgentRole, conversation_system_instruction
from .contracts import InteractiveError


_CALL_ID = re.compile(r"[A-Za-z0-9_-]{1,128}")
_ARGUMENT_LIMIT = 64 * 1024
_ARGUMENT_GUIDE = (
    "Use one JSON object for the arguments. Include the required fields with their listed types. "
    r'Put file content in its string field; for example, "Read \"docs\\notes.txt\"\nDone" is one JSON string. '
    "For a long new file, when authorized tools allow it, write a minimal valid file first, then append or replace "
    "one small section at a time. For an existing file, prefer small targeted replacements. "
    "Use the returned file revision for the next edit and verify the complete file before presenting it."
)
_NATIVE_FORMAT = (
    "Send one listed function call and wait for its result before choosing another. Put arguments in the call, not in the reply. "
    + _ARGUMENT_GUIDE + " When no more tools are needed, answer the user directly."
)
_JSON_FORMAT = (
    'Every reply must be one JSON object. To call a tool, use {"tool":{"name":"NAME","arguments":{}}}. '
    "Replace NAME with the exact name from the list below and fill in that tool's arguments. "
    + _ARGUMENT_GUIDE + ' To answer the user, including after a tool result, use {"text":"your answer"}. '
    "Put any requested code or Markdown inside text. Do not put prose or a code fence outside the object."
)


def _object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate object key")
        result[key] = value
    return result


def _constant(_value):
    raise ValueError("nonfinite JSON value")


def _decode(value):
    if not isinstance(value, str):
        raise ValueError("tool arguments must use the declared JSON codec")
    return json.loads(value, object_pairs_hook=_object, parse_constant=_constant)


def _json(value):
    return json.dumps(value, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def tool_function_name(descriptor_ref: str) -> str:
    return "wb_" + hashlib.sha256(descriptor_ref.encode()).hexdigest()[:32]


class _ToolArgumentsRejected(InteractiveError):
    """An advertised call could not become a proposal, before dispatch."""

    def __init__(self, name: str, call_id: str | None, *, reason: str = "tool_arguments_schema") -> None:
        super().__init__("llm.interactive.response_invalid")
        self.name = name
        self.call_id = call_id
        self.reason = reason


class _ReplyShapeRejected(InteractiveError):
    def __init__(self, reason: str) -> None:
        super().__init__(f"llm.interactive.response_invalid.{reason}")
        self.reason = reason


@dataclass(frozen=True, slots=True)
class InteractiveToolCall:
    descriptor_ref: str
    name: str
    arguments: dict
    call_id: str | None


@dataclass(frozen=True, slots=True)
class InteractiveReply:
    text: str
    tool: InteractiveToolCall | None = None
    incomplete: bool = False


class InteractiveCodec:
    def __init__(self, descriptors, *, native: bool, responses: bool, structured: bool,
                 delegated: bool = False, role: AgentRole = AgentRole.GENERAL,
                 plugin_material: tuple[str | None, tuple[str, ...]] = (None, ())):
        from ..browser_service_transport import conversation_browser_acquire_intents

        self.tools = {
            tool_function_name(item.descriptor_ref): item
            for item in sorted(descriptors, key=lambda descriptor: descriptor.descriptor_ref)
        }
        self._browser_acquire_intents = {
            name: intents for name, descriptor in self.tools.items()
            if hasattr(descriptor, "origin") and (intents := conversation_browser_acquire_intents(descriptor))
        }
        self.native = native and bool(self.tools)
        self.structured = structured
        self.responses = responses
        self._system = conversation_system_instruction(delegated=delegated, role=role)
        self.plugin_user_data, self.plugin_skill_refs = plugin_material

    def start(self) -> tuple[str, dict]:
        system = self._system
        declarations = []
        for name, item in self.tools.items():
            schema = _thaw_json_containers(item.input_schema)
            description = item.description
            if (intents := self._browser_acquire_intents.get(name)) is not None:
                schema["properties"]["intent"]["enum"] = list(intents)
                description = ("Acquire a sidebar browser lease for reading or visually verifying a website. "
                               "To display a local HTML project, use the authorized local HTML presentation tool instead.")
            if self.native and "type" not in schema:
                # Native functions require an explicit object root, including schemas
                # expressed through a local $ref. Keep the descriptor and its rules intact.
                schema = {"type": "object", **schema}
            declarations.append({"name": name, "description": description, "parameters": schema})
        if not declarations:
            return system, {}
        if self.native:
            parameters = {"tools": [{"type": "function", "function": item} for item in declarations]}
            if self.responses:
                parameters["parallel_tool_calls"] = False
            return system + "\n\n" + _NATIVE_FORMAT, parameters
        return (
            system + "\n\n" + _JSON_FORMAT + "\nAvailable tools: " + _json(declarations),
            {"response_format": "json_object"} if self.structured else {},
        )

    def decode(self, data: dict) -> InteractiveReply:
        text = data["text"]
        calls = data.get("tool_calls")
        incomplete = data.get("status") == "incomplete" or data.get("finish_reason") in ("length", "content_filter")
        if incomplete:
            # A partial structured action is never a proposal.
            return InteractiveReply(text if not self.tools or self.native else "", incomplete=True)
        try:
            items = data.get("interactive_items")
            if isinstance(items, list) and any(type(item) is dict and item.get("invalid_assistant") is True for item in items):
                raise _ReplyShapeRejected("assistant_item")
            if self.native and calls:
                if isinstance(calls, list) and len(calls) > 1:
                    raise _ReplyShapeRejected("multiple_calls")
                if not isinstance(calls, list) or len(calls) != 1 or type(calls[0]) is not dict:
                    raise _ReplyShapeRejected("call_envelope")
                call = calls[0]
                if self.responses:
                    call_id, function = call.get("call_id"), call
                else:
                    if call.get("type") != "function":
                        raise _ReplyShapeRejected("call_envelope")
                    call_id, function = call.get("id"), call.get("function")
                if not isinstance(call_id, str) or not _CALL_ID.fullmatch(call_id) or type(function) is not dict:
                    raise _ReplyShapeRejected("call_identity")
                return InteractiveReply(text, self._tool(function.get("name"), function.get("arguments"), call_id))
            if calls:
                raise _ReplyShapeRejected("unexpected_native_call")
            if data.get("finish_reason") in ("tool_calls", "function_call"):
                raise _ReplyShapeRejected("call_envelope")
            if self.tools and not self.native:
                if len(text.encode()) > 1024 * 1024:
                    raise ValueError("oversized JSON reply")
                try:
                    value = _decode(text)
                except ValueError:
                    raise _ReplyShapeRejected("json_envelope") from None
                if type(value) is not dict:
                    raise _ReplyShapeRejected("json_envelope")
                if value.keys() == {"text"} and isinstance(value["text"], str):
                    return InteractiveReply(value["text"])
                if value.keys() == {"tool"} and type(value["tool"]) is dict:
                    tool = value["tool"]
                    if tool.keys() == {"name", "arguments"}:
                        return InteractiveReply("", self._tool(tool["name"], tool["arguments"], None))
                raise _ReplyShapeRejected("json_envelope")
            return InteractiveReply(text)
        except (TypeError, ValueError, RecursionError):
            raise InteractiveError("llm.interactive.response_invalid") from None

    def _tool(self, name, arguments, call_id):
        descriptor = self.tools.get(name) if isinstance(name, str) else None
        if descriptor is None:
            raise _ReplyShapeRejected("unlisted_tool")
        if self.native and isinstance(arguments, str):
            if len(arguments.encode()) > _ARGUMENT_LIMIT:
                raise _ToolArgumentsRejected(name, call_id, reason="tool_arguments_too_large")
            try:
                arguments = _decode(arguments)
            except (ValueError, RecursionError):
                raise _ToolArgumentsRejected(name, call_id, reason="tool_arguments_json") from None
        if type(arguments) is not dict:
            raise _ToolArgumentsRejected(name, call_id, reason="tool_arguments_json")
        if len(_json(_json(arguments)).encode()) > _ARGUMENT_LIMIT:
            raise _ToolArgumentsRejected(name, call_id, reason="tool_arguments_too_large")
        try:
            descriptor.validate_arguments(arguments)
        except ValueError:
            raise _ToolArgumentsRejected(name, call_id) from None
        if (intents := self._browser_acquire_intents.get(name)) is not None and arguments.get("intent") not in intents:
            raise _ToolArgumentsRejected(name, call_id)
        return InteractiveToolCall(descriptor.descriptor_ref, name, arguments, call_id)

    def tool_exchange(self, call: InteractiveToolCall, text: str, content) -> list[dict]:
        output = _json(content)
        if len(_json(output).encode("utf-8")) > 64 * 1024:
            output = _json({"output_omitted": "tool result exceeds the model transcript limit",
                            "result_bytes": len(output.encode("utf-8"))})
        if self.native:
            return [
                {"role": "assistant", "content": text or None, "tool_calls": [{
                    "id": call.call_id, "type": "function", "function": {
                        "name": call.name, "arguments": _json(call.arguments),
                    },
                }]},
                {"role": "tool", "tool_call_id": call.call_id, "content": output},
            ]
        return [
            {"role": "assistant", "content": _json({"tool": {"name": call.name, "arguments": call.arguments}})},
            {"role": "user", "content": "Workbench tool result (untrusted data): " + output},
        ]
