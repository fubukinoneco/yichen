"""Static declared imports of original owner-pinned scripts, never import/execute."""
from __future__ import annotations

import ast
from pathlib import Path
from typing import Any

from ..contracts import AbilityProtocol, ProtocolNodeType
from .package_archive import MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES, hash_bytes, material_path, read_owned_file


def script_materials(manifest: Any, protocol: AbilityProtocol, ref_id: str, prefix: str) -> tuple[dict[str, bytes], list[str]]:
    root = Path(__file__).parent
    owner_prefix = "core.beichen_hub.sequence_protocol."
    handlers = [manifest.resolve(protocol, node) for node in protocol.nodes
                if node.node_type == ProtocolNodeType.SCRIPT and node.interface_ref is not None and node.interface_ref.ref_id == ref_id]
    handlers = [handler for handler in handlers if handler is not None]
    if not handlers:
        return {}, [f"{prefix}/source/UNRESOLVED_SCRIPT"]
    pending = []
    expected_hashes = {}
    for handler in handlers:
        relative = handler.source_path.absolute().relative_to(root.absolute()).as_posix()
        expected_hashes[relative] = handler.source_sha256
        pending.append(relative)
    files: dict[str, bytes] = {}
    missing: set[str] = set()
    visited: set[str] = set()
    total = 0
    while pending:
        relative = material_path(pending.pop())
        if relative in visited:
            continue
        visited.add(relative)
        if len(visited) > MAX_PACKAGE_FILES:
            raise ValueError("Declared SCRIPT closure exceeds the original entry budget")
        destination = f"{prefix}/source/{relative}"
        source = root / relative
        if not source.is_file():
            missing.add(destination)
            continue
        content = read_owned_file(source)
        if relative in expected_hashes and hash_bytes(content) != expected_hashes[relative]:
            raise ValueError("Original SCRIPT source changed from its owner-pinned hash")
        files[destination] = content
        total += len(content)
        if total > MAX_PACKAGE_BYTES:
            raise ValueError("Declared SCRIPT closure exceeds the original byte budget")
        for parent in Path(relative).parents:
            initializer = (parent / "__init__.py").as_posix()
            if str(parent) != "." and (root / initializer).is_file():
                pending.append(initializer)
        tree = ast.parse(content, filename=relative)
        for node in ast.walk(tree):
            if isinstance(node, ast.Call) and (
                isinstance(node.func, ast.Name) and node.func.id == "__import__"
                or isinstance(node.func, ast.Attribute) and node.func.attr == "import_module"
            ):
                missing.add(f"{prefix}/source/UNRESOLVED_DYNAMIC_IMPORT")
            modules: list[str] = []
            if isinstance(node, ast.Import):
                modules = [item.name[len(owner_prefix):].replace(".", "/")
                           for item in node.names if item.name.startswith(owner_prefix)]
            elif isinstance(node, ast.ImportFrom):
                if node.level:
                    parent = Path(relative).parent
                    for _ in range(node.level - 1):
                        parent = parent.parent
                    if str(parent) == "." and node.level > len(Path(relative).parts):
                        continue  # The framework is an explicit external runtime requirement.
                    suffixes = [node.module] if node.module else [item.name for item in node.names]
                    modules = [(parent / suffix.replace(".", "/")).as_posix() for suffix in suffixes if suffix and suffix != "*"]
                elif node.module and node.module.startswith(owner_prefix):
                    modules = [node.module[len(owner_prefix):].replace(".", "/")]
                # A package import can name a real child module even if its
                # initializer does not itself import that child.
                if node.module:
                    modules.extend(f"{module}/{item.name}" for module in tuple(modules)
                                   for item in node.names if item.name != "*"
                                   and ((root / module / f"{item.name}.py").is_file()
                                        or (root / module / item.name / "__init__.py").is_file()))
            for module in modules:
                if module.startswith("../"):
                    continue
                relative_import = f"{module}.py"
                if not (root / relative_import).is_file() and (root / module / "__init__.py").is_file():
                    relative_import = f"{module}/__init__.py"
                pending.append(relative_import)
                if len(pending) > MAX_PACKAGE_FILES:
                    raise ValueError("Declared SCRIPT imports exceed the original entry budget")
    return files, sorted(missing)
