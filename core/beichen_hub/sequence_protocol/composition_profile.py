from __future__ import annotations

from typing import Any

from jsonschema import Draft202012Validator

from ..capabilities.tool_package_contracts import MaterialExecutionRef, ToolBinding
from ..contracts import AbilityProtocol, ProtocolNodeType
from .node_arguments import argument_bindings


SUPPORTED_NODE_TYPES = frozenset({ProtocolNodeType.TOOL, ProtocolNodeType.SCRIPT,
    ProtocolNodeType.MCP, ProtocolNodeType.SKILL, ProtocolNodeType.PROTOCOL,
    ProtocolNodeType.CONDITION, ProtocolNodeType.OUTPUT})


def validate_structure(protocol: AbilityProtocol) -> None:
    if protocol.protocol_id.startswith("beichen."):
        raise ValueError("The beichen namespace is reserved for release-owned protocols")
    if protocol.allow_normal_users:
        raise ValueError("Standard authoring cannot declare role or governance authority")
    allowed_metadata = {"protocol_markdown", "registration_prompt", "input_schema", "output_schema", "loop_limits"}
    if set(protocol.metadata) - allowed_metadata:
        raise ValueError("Protocol metadata cannot declare approval, authority or runtime implementations")
    for key in ("protocol_markdown", "registration_prompt"):
        if key in protocol.metadata and (not isinstance(protocol.metadata[key], str) or len(protocol.metadata[key]) > 8192):
            raise ValueError("Descriptive protocol metadata must be strings of at most 8192 characters")
    for key in ("input_schema", "output_schema"):
        if key in protocol.metadata:
            schema = protocol.metadata[key]
            if not isinstance(schema, dict) or schema.get("type") != "object":
                raise ValueError("Protocol input/output schemas must describe JSON objects")
            Draft202012Validator.check_schema(schema)
            _no_external_refs(schema)
    limits = protocol.metadata.get("loop_limits")
    if limits is not None and (
        not isinstance(limits, dict) or set(limits) != {"max_steps", "max_node_visits"}
        or type(limits["max_steps"]) is not int or not 1 <= limits["max_steps"] <= 4096
        or type(limits["max_node_visits"]) is not int or not 1 <= limits["max_node_visits"] <= 256
    ):
        raise ValueError("Loop limits must contain bounded integer max_steps and max_node_visits")
    if len(protocol.nodes) > 64 or any(node.node_type not in SUPPORTED_NODE_TYPES for node in protocol.nodes):
        raise ValueError("Standard authoring supports TOOL/SCRIPT/MCP/SKILL/PROTOCOL and CONDITION/OUTPUT with real owners only")
    nodes = {node.node_id: node for node in protocol.nodes}
    outgoing: dict[str, list[Any]] = {key: [] for key in nodes}
    for edge in protocol.bindings:
        outgoing[edge.from_node].append(edge)
    seen: set[str] = set()
    active: set[str] = set()

    def visit(identifier: str) -> None:
        if identifier in active:
            if limits is None:
                raise ValueError("Cycles require explicit loop limits within the original runtime allowance")
            return
        if identifier in seen:
            return
        active.add(identifier)
        node = nodes[identifier]
        edges = outgoing[identifier]
        if node.node_type == ProtocolNodeType.OUTPUT:
            if edges:
                raise ValueError("OUTPUT must be terminal")
        elif not edges:
            raise ValueError("Every non-output node needs a terminal path")
        if len(edges) > 1:
            labels = [edge.label for edge in edges if not edge.is_default]
            if (node.node_type != ProtocolNodeType.CONDITION or sum(edge.is_default for edge in edges) != 1
                    or any(not label for label in labels) or len(set(labels)) != len(labels)):
                raise ValueError("Branches require a CONDITION with unique labels and one default")
        if any(edge.condition for edge in edges):
            raise ValueError("Conditions use declared route labels, not executable expressions")
        metadata = node.metadata
        if node.node_type == ProtocolNodeType.CONDITION:
            if metadata:
                raise ValueError("CONDITION uses the previous typed output route and cannot declare executable metadata")
        elif node.node_type == ProtocolNodeType.OUTPUT:
            if set(metadata) - {"argument_bindings"}:
                raise ValueError("OUTPUT metadata permits typed output bindings only")
            argument_bindings(node)
        else:
            allowed = {"argument_bindings", "owner_binding", "owner_binding_hash", "material_execution_ref"}
            if node.node_type == ProtocolNodeType.TOOL:
                allowed.add("tool_argument_bindings")
            if set(metadata) - allowed:
                raise ValueError("Node metadata cannot choose implementation paths or execution authority")
            argument_bindings(node)
            binding_data = metadata.get("owner_binding")
            if binding_data is None:
                if node.node_type != ProtocolNodeType.TOOL:
                    raise ValueError("Managed nodes require their precise owned binding")
            else:
                binding = ToolBinding.model_validate(binding_data)
                if binding.kind.value != node.node_type.value or (
                    node.interface_ref is not None and node.interface_ref.ref_id != binding.ref_id
                ):
                    raise ValueError("The node and its execution-owner binding must reference the same kind and ID")
                if not binding.definition_hash:
                    raise ValueError("Managed node bindings require an exact content definition pin")
            binding_hash = metadata.get("owner_binding_hash")
            if binding_hash is not None and (
                not isinstance(binding_hash, str) or len(binding_hash) != 64
                or any(char not in "0123456789abcdef" for char in binding_hash)
            ):
                raise ValueError("The owned binding hash must be an exact public SHA-256 pin")
            material = metadata.get("material_execution_ref")
            if material is not None:
                ref = MaterialExecutionRef.model_validate(material)
                if binding_data is None or (ref.kind, ref.ref_id, ref.version, ref.material_path, ref.entrypoint) != (
                    binding.kind.value, binding.ref_id, binding.version,
                    "materials/mcp_connection.json" if binding.kind.value == "mcp" else binding.material_path,
                    binding.entrypoint,
                ) or binding_hash not in {None, ref.binding_hash}:
                    raise ValueError("The material execution address and exact graph owner binding must agree")
        for edge in edges:
            visit(edge.to_node)
        active.remove(identifier)
        seen.add(identifier)

    visit(protocol.entry_node)
    if seen != set(nodes):
        raise ValueError("All nodes must be reachable from the entry")
    terminal_paths = {node.node_id for node in protocol.nodes if node.node_type == ProtocolNodeType.OUTPUT}
    while True:
        reachable = terminal_paths | {key for key, edges in outgoing.items() if any(edge.to_node in terminal_paths for edge in edges)}
        if reachable == terminal_paths:
            break
        terminal_paths = reachable
    if terminal_paths != set(nodes):
        raise ValueError("Every node must have a reachable OUTPUT path")


def validate_data_bindings(protocol: AbilityProtocol, contracts: dict[str, tuple[dict[str, Any], dict[str, Any] | None]]) -> None:
    nodes = {node.node_id: node for node in protocol.nodes}
    predecessors = {key: set() for key in nodes}
    for edge in protocol.bindings:
        predecessors[edge.to_node].add(edge.from_node)
    dominators = {key: ({key} if key == protocol.entry_node else set(nodes)) for key in nodes}
    while True:
        updated = dict(dominators)
        for key in nodes:
            if key != protocol.entry_node:
                updated[key] = {key} | set.intersection(*(dominators[parent] for parent in predecessors[key]))
        if updated == dominators:
            break
        dominators = updated
    for identifier, node in nodes.items():
        bindings = argument_bindings(node)
        input_schema = contracts.get(identifier, ({"type": "object"}, None))[0]
        validator = Draft202012Validator(input_schema)
        fields = input_schema.get("properties", {})
        if set(input_schema.get("required", ())) - set(bindings):
            raise ValueError("Every required tool argument needs a declared binding")
        if input_schema.get("additionalProperties") is False and set(bindings) - set(fields):
            raise ValueError("Tool argument bindings contain undeclared fields")
        literal = {key: value["literal"] for key, value in bindings.items() if "literal" in value}
        if all("literal" in value for value in bindings.values()):
            validator.validate(literal)
        else:
            for key, value in literal.items():
                if key in fields:
                    for error in validator.descend(value, fields[key]):
                        raise error
        for field, binding in bindings.items():
            source: dict[str, Any] | None = None
            source_root: dict[str, Any] | None = None
            if "context_key" in binding:
                source_root = protocol.metadata.get("input_schema")
                source = source_root.get("properties", {}).get(binding["context_key"]) if source_root else None
            elif "node_output" in binding:
                ref = binding["node_output"]
                if ref["node_id"] == identifier or ref["node_id"] not in dominators[identifier]:
                    raise ValueError("A node_output binding must reference an already completed node on every incoming path")
                source_root = contracts.get(ref["node_id"], ({}, None))[1]
                source = source_root
                for part in ref["path"]:
                    source = _resolve_schema(source, source_root)
                    source = source.get("properties", {}).get(part) if source else None
            if source is not None and field in fields:
                target = _resolve_schema(fields[field], input_schema)
                source = _resolve_schema(source, source_root)
                if not _compatible(source or {}, target or {}):
                    raise ValueError("A typed data binding cannot satisfy its destination input schema")


def _compatible(source: dict[str, Any], target: dict[str, Any]) -> bool:
    if not target or source == target:
        return True
    source_type, target_type = source.get("type"), target.get("type")
    if source_type is None or target_type is None:
        return False
    if source_type != target_type and not (source_type == "integer" and target_type == "number"):
        return False
    # Complex refinements need an identical schema; runtime still checks every value.
    return set(target) <= {"type", "title", "description"}


def _resolve_schema(schema: dict[str, Any] | None, root: dict[str, Any] | None) -> dict[str, Any] | None:
    for _ in range(32):
        if schema is None or "$ref" not in schema:
            return schema
        reference = schema["$ref"]
        if not isinstance(reference, str) or not reference.startswith("#/") or root is None:
            raise ValueError("Schemas require locally resolvable JSON references")
        value: Any = root
        for part in reference[2:].split("/"):
            value = value[part.replace("~1", "/").replace("~0", "~")]
        schema = value
    raise ValueError("Schema references exceed the bounded resolution depth")


def _no_external_refs(value: Any) -> None:
    if isinstance(value, dict):
        if "$ref" in value and not str(value["$ref"]).startswith("#/"):
            raise ValueError("Protocol schemas cannot retrieve external references")
        for item in value.values():
            _no_external_refs(item)
    elif isinstance(value, list):
        for item in value:
            _no_external_refs(item)
