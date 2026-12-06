from __future__ import annotations

from collections.abc import Mapping
from copy import deepcopy
from typing import Any

from ..contracts import ProtocolNode


PROTOCOL_INPUTS = "_protocol_inputs"
PROTOCOL_NODE_OUTPUTS = "_protocol_node_outputs"


def argument_bindings(node: ProtocolNode) -> dict[str, Any]:
    if "argument_bindings" in node.metadata and "tool_argument_bindings" in node.metadata:
        raise ValueError("declare one argument binding format, not both")
    bindings = node.metadata.get("argument_bindings", node.metadata.get("tool_argument_bindings", {}))
    if not isinstance(bindings, dict) or len(bindings) > 128:
        raise ValueError("node argument bindings must be a bounded object")
    for key, binding in bindings.items():
        if not isinstance(key, str) or not key or len(key) > 128 or key.startswith("_") or not isinstance(binding, dict):
            raise ValueError("node arguments require public names and typed bindings")
        if set(binding) == {"literal"}:
            continue
        if set(binding) == {"context_key"}:
            value = binding["context_key"]
            if isinstance(value, str) and value and not value.startswith("_"):
                continue
        if set(binding) == {"node_output"}:
            value = binding["node_output"]
            if isinstance(value, dict) and set(value) == {"node_id", "path"}:
                path = value["path"]
                if (isinstance(value["node_id"], str) and value["node_id"]
                        and not value["node_id"].startswith("_") and isinstance(path, list)
                        and len(path) <= 16
                        and all(isinstance(part, str) and part and not part.startswith("_") for part in path)):
                    continue
        raise ValueError("arguments permit literal, public context_key, or typed public node_output bindings")
    return bindings


def resolve_node_arguments(node: ProtocolNode, context: Mapping[str, Any]) -> dict[str, Any]:
    # Runtime-owned namespaces are never populated from node output fields.
    # The fallback supports existing direct adapters outside ProtocolRuntime.
    inputs = context.get(PROTOCOL_INPUTS, context)
    outputs = context.get(PROTOCOL_NODE_OUTPUTS, context)
    arguments: dict[str, Any] = {}
    for key, binding in argument_bindings(node).items():
        if "literal" in binding:
            arguments[key] = deepcopy(binding["literal"])
        elif "context_key" in binding:
            arguments[key] = deepcopy(inputs[binding["context_key"]])
        else:
            ref = binding["node_output"]
            value = outputs[ref["node_id"]]
            for part in ref["path"]:
                if not isinstance(value, Mapping):
                    raise ValueError("node_output paths traverse JSON object fields only")
                value = value[part]
            arguments[key] = deepcopy(value)
    return arguments
