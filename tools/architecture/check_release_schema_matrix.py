from __future__ import annotations

import ast
import hashlib
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]
MATRIX_PATH = ROOT / "architecture/release_schema_matrix.json"
SIDECAR_MATRIX_PATH = ROOT / "architecture/sidecar_schema_matrix.json"
PERSISTENT_CATALOG_PATH = ROOT / "architecture/persistent_owner_catalog.json"
SIDECAR_SCHEMA_PATH = ROOT / "core/beichen_hub/state_store/schema.py"
PERSONAL_PIXEL_SCHEMA_PATH = ROOT / "apps/yichen-desktop/src-tauri/src/personal_pixel_sources.rs"
NOTEBOOK_SCHEMA_PATH = ROOT / "crates/yichen-notebook/src/lib.rs"
MULTIMEDIA_SCHEMA_PATH = ROOT / "apps/yichen-desktop/src-tauri/src/multimedia_store.rs"
RESEARCH_READER_SCHEMA_PATH = ROOT / "components/system/yichen.research_reader/frontend/controller.ts"
DOCUMENT_STORE_SCHEMA_PATH = ROOT / "apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts"
CONVERSATION_CACHE_SCHEMA_PATH = ROOT / "crates/yichen-transfer/src/host.rs"
CONVERSATION_SUBMITTED_SCHEMA_PATH = ROOT / "crates/yichen-transfer/src/conversation_submitted_media.rs"
COMPONENT_METADATA_SCHEMA_PATH = ROOT / "apps/yichen-desktop/src-tauri/src/component_instance_persistence.rs"
TS_VERSION_READER = ROOT / "tools/architecture/read-ts-persistence-version.mjs"

MODULE_SOURCES = {
    "beichen.governance": ROOT / "crates/yichen-xingshi-runtime/src/governance.rs",
    "yichen.jobs": ROOT / "crates/yichen-jobs/src/queue.rs",
    "yichen.journal": ROOT / "crates/yichen-journal/src/lib.rs",
    "yichen.localfiles": ROOT / "crates/yichen-local-files/src/storage.rs",
    "yichen.planning": ROOT / "crates/yichen-planning/src/store.rs",
    "yichen.modstore": ROOT / "crates/yichen-mod-store/src/lib.rs",
    "yichen.resource": ROOT / "crates/yichen-resource/src/storage.rs",
    "yichen.resource.externalcollection": ROOT
    / "crates/yichen-resource/src/external_collection/postgres_store.rs",
    "yichen.server": ROOT / "crates/yichen-server/src/store.rs",
    "yichen.transfer": ROOT / "crates/yichen-transfer/src/storage.rs",
    "yichen.xingshi.formal": ROOT / "crates/yichen-xingshi-runtime/src/migration.rs",
    "yichen.xingshi.memoryrepair": ROOT / "crates/yichen-xingshi-runtime/src/formal_memory_repair.rs",
    "yichen.xingshi.knowledge": ROOT / "crates/yichen-xingshi-bridge/src/knowledge.rs",
    "yichen.xingshi.migration": ROOT / "crates/yichen-xingshi-runtime/src/migration_owner.rs",
    "yichen.xingshi.resource": ROOT / "crates/yichen-xingshi-bridge/src/lib.rs",
}


def current_sidecar_schema_version(path: Path) -> int:
    name = "RUNTIME_STATE_SCHEMA_VERSION"
    tree = ast.parse(path.read_text(encoding="utf-8"))
    declarations = [node for node in tree.body if isinstance(node, (ast.Assign, ast.AnnAssign))
                    and any(isinstance(target, ast.Name) and target.id == name
                            for target in (node.targets if isinstance(node, ast.Assign) else [node.target]))]
    bindings = [node for node in ast.walk(tree) if isinstance(node, ast.Name)
                and node.id == name and isinstance(node.ctx, ast.Store)]
    if len(declarations) != 1 or len(bindings) != 1:
        raise ValueError("runtime schema version must have one module-level literal declaration")
    declaration = declarations[0]
    if isinstance(declaration, ast.Assign) and len(declaration.targets) != 1:
        raise ValueError("runtime schema version cannot share an assignment")
    value = declaration.value
    if not isinstance(value, ast.Constant) or type(value.value) is not int or value.value < 1:
        raise ValueError("runtime schema version must be a positive integer literal")
    return value.value


def current_persistent_schema_versions() -> dict[tuple[str, str, str], int]:
    return {
        ("beichen.runtime_state", "sqlite", "runtime_state"): current_sidecar_schema_version(SIDECAR_SCHEMA_PATH),
        ("yichen.component_instance_metadata", "json", "component_instance_metadata"): current_rust_schema_version(COMPONENT_METADATA_SCHEMA_PATH, "METADATA_SCHEMA_VERSION", "u16"),
        ("yichen.personal_pixel_room", "sqlite", "personal_pixel_room"): current_personal_pixel_schema_version(PERSONAL_PIXEL_SCHEMA_PATH),
        ("yichen.notebook", "sqlite", "notebook"): current_rust_schema_version(NOTEBOOK_SCHEMA_PATH, "STORE_VERSION", "u16"),
        ("yichen.multimedia", "json", "playlists"): current_rust_schema_version(MULTIMEDIA_SCHEMA_PATH, "SCHEMA_VERSION", "u16"),
        ("yichen.research_reader", "json", "research_reader_state"): current_typescript_schema_version(RESEARCH_READER_SCHEMA_PATH, "RESEARCH_READER_STATE_VERSION"),
        ("yichen.component_user_data.document", "chunked_files", "document"): current_typescript_schema_version(DOCUMENT_STORE_SCHEMA_PATH, "USER_DATA_DOCUMENT_FORMAT_VERSION"),
        ("yichen.transfer.conversation_receive_cache", "json", "receive_cache"): current_rust_schema_version(CONVERSATION_CACHE_SCHEMA_PATH, "CONVERSATION_RECEIVE_CACHE_SCHEMA_VERSION", "u16"),
        ("yichen.transfer.conversation_submitted_media", "json", "submitted_media"): current_rust_schema_version(CONVERSATION_SUBMITTED_SCHEMA_PATH, "CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3", "u16"),
    }


def sidecar_schema_failures() -> list[str]:
    try:
        matrix = json.loads(SIDECAR_MATRIX_PATH.read_text(encoding="utf-8"))
        actual = current_persistent_schema_versions()
    except (OSError, ValueError, SyntaxError, subprocess.SubprocessError) as error:
        return [f"sidecar schema declaration unavailable or invalid: {error}"]
    if (not isinstance(matrix, dict) or set(matrix) != {"schema_version", "families"}
            or type(matrix["schema_version"]) is not int or matrix["schema_version"] != 2
            or not isinstance(matrix["families"], list) or len(matrix["families"]) != len(actual)):
        return ["sidecar schema matrix requires the complete version-two persistent owner declaration"]
    declared = {}
    previous = None
    for family in matrix["families"]:
        if (not isinstance(family, dict)
                or set(family) != {"owner", "engine", "schema_name", "target_version"}
                or any(not isinstance(family[field], str) for field in ("owner", "engine", "schema_name"))
                or type(family["target_version"]) is not int):
            return ["sidecar schema matrix has an invalid persistent family"]
        key = (family["owner"], family["engine"], family["schema_name"])
        if previous is not None and previous >= key:
            return ["sidecar schema matrix requires sorted unique persistent families"]
        declared[key] = family["target_version"]
        previous = key
    if declared != actual:
        return ["sidecar schema matrix differs from the exact persistent owner versions"]
    return []


def main() -> int:
    matrix = json.loads(MATRIX_PATH.read_text(encoding="utf-8"))
    failures: list[str] = []

    if matrix.get("schema_version") != 1:
        failures.append("release schema matrix must use schema_version 1")
    if matrix.get("product") != "yichen":
        failures.append("release schema matrix product must be yichen")
    if matrix.get("platform") != "windows-x86_64":
        failures.append("release schema matrix platform must be windows-x86_64")
    if matrix.get("postgres_major_version") != 17:
        failures.append("release schema matrix must target the bundled PostgreSQL 17 runtime")

    workspace = matrix.get("database_scopes", {}).get("workspace")
    if not isinstance(workspace, dict):
        failures.append("workspace schema scope is required")
        workspace = {}
    if workspace.get("minimum_readable") != 0:
        failures.append("workspace fresh schema state must remain readable as version 0")

    declared = workspace.get("modules", [])
    if not isinstance(declared, list):
        failures.append("workspace modules must be a list")
        declared = []
    declared_versions: dict[str, int] = {}
    for entry in declared:
        if not isinstance(entry, dict):
            failures.append("workspace schema module entry must be an object")
            continue
        module = entry.get("module")
        version = entry.get("target_version")
        if not isinstance(module, str) or type(version) is not int or version < 1:
            failures.append(f"invalid workspace schema entry: {entry!r}")
            continue
        if module in declared_versions:
            failures.append(f"duplicate workspace schema module: {module}")
        declared_versions[module] = version

    actual_versions = {module: current_migration_version(path, module) for module, path in MODULE_SOURCES.items()}
    if declared_versions != actual_versions:
        failures.append(
            "release schema matrix differs from current owned migration sets: "
            f"declared={declared_versions}, actual={actual_versions}"
        )
    failures.extend(sidecar_schema_failures())
    failures.extend(persistent_catalog_failures())

    postgres = (ROOT / "apps/yichen-desktop/src-tauri/src/postgres.rs").read_text(
        encoding="utf-8"
    )
    migration = (ROOT / "crates/yichen-postgres-runtime/src/migration.rs").read_text(
        encoding="utf-8"
    )
    upgrade = (ROOT / "crates/yichen-runtime/src/upgrade.rs").read_text(encoding="utf-8")
    for required in (
        "DatabaseProvisionOutcome::AlreadyExists",
        "migration_status",
        "PostgresBackupService::new",
        "create_backup(",
        "validate_restore(&backup)",
        "for migration in &migrations",
    ):
        if required not in postgres:
            failures.append(f"desktop workspace migration gate missing: {required}")
    backup_start = postgres.find("PostgresBackupService::new")
    apply_start = postgres.find("for migration in &migrations")
    if backup_start == -1 or apply_start == -1 or backup_start > apply_start:
        failures.append("workspace migration backup must happen before applying module migrations")
    for required in (
        "pub struct MigrationStatus",
        "pub fn migration_status",
        "fn migration_registry_exists",
        'SELECT pg_advisory_lock($1)',
        "self.apply_migrations_locked(&mut client, set)",
        "batch_execute(REGISTRY_BOOTSTRAP_SQL)",
    ):
        if required not in migration:
            failures.append(f"migration preflight contract missing: {required}")
    lock_start = migration.find('SELECT pg_advisory_lock($1)')
    registry_start = migration.find("batch_execute(REGISTRY_BOOTSTRAP_SQL)")
    if lock_start == -1 or registry_start == -1 or lock_start > registry_start:
        failures.append("migration advisory lock must cover registry bootstrap and apply")
    if "|| self.module_schemas.is_empty()" not in upgrade:
        failures.append("release manifest must reject an empty module schema matrix")

    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print(f"Release schema matrix passed for {len(actual_versions)} workspace modules.")
    print("Sidecar schema matrix passed for exact persistent SQLite/JSON/chunked-file owners.")
    print("Persistent owner catalog passed with typed codecs and explicit external dependencies.")
    print("Vision tool-local settings remain not_composed, not a Data backup or admitted runtime owner.")
    return 0


def _rust_tokens(source: str) -> list[str]:
    # Keep literals atomic so SQL, comments and error closures cannot supply fake declarations.
    pattern = re.compile(
        r'\s+|//[^\n]*|/\*|(?:b|c)?r(#{0,255})"|(?:b|c)?"(?:\\.|[^"\\])*"|'
        r"'(?:\\(?:u\{[^}]*\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])'|"
        r"[A-Za-z_][A-Za-z_0-9]*|[0-9]+|::|[^\s]",
        re.DOTALL,
    )
    tokens: list[str] = []
    position = 0
    while position < len(source):
        match = pattern.match(source, position)
        assert match is not None
        token = match.group()
        end = match.end()
        if token == "/*":
            depth = 1
            while depth:
                marker = re.search(r"/\*|\*/", source[end:])
                if marker is None:
                    raise ValueError("unterminated Rust comment")
                depth += 1 if marker.group() == "/*" else -1
                end += marker.end()
        elif match.group(1) is not None:
            terminator = '"' + match.group(1)
            closing = source.find(terminator, end)
            if closing == -1:
                raise ValueError("unterminated Rust raw string")
            end = closing + len(terminator)
            tokens.append(source[position:end])
        elif not token.isspace() and not token.startswith("//"):
            if token == '"':
                raise ValueError("unterminated Rust string")
            tokens.append(token)
        position = end
    return tokens


def current_personal_pixel_schema_version(path: Path) -> int:
    return current_rust_schema_version(path, "PERSONAL_PIXEL_ROOM_SCHEMA_VERSION", "u32")


def current_typescript_schema_version(path: Path, name: str) -> int:
    bundled_node = ROOT / "var/build-tools/node-v24.22.1-win-x64/node.exe"
    node = str(bundled_node) if bundled_node.is_file() else shutil.which("node")
    if node is None:
        raise ValueError("TypeScript persistence version requires the prepared Node runtime")
    result = subprocess.run([node, str(TS_VERSION_READER), str(path), name], cwd=ROOT,
                            capture_output=True, text=True, check=False, timeout=30)
    if result.returncode != 0:
        raise ValueError(f"TypeScript persistence version is not one actual literal: {path.name}")
    version = json.loads(result.stdout)
    if type(version) is not int or not 1 <= version <= 2**32 - 1:
        raise ValueError("TypeScript persistence version must be a positive u32 literal")
    return version


def current_rust_schema_version(path: Path, name: str, scalar_type: str) -> int:
    maximum = {"u16": 2**16 - 1, "u32": 2**32 - 1}[scalar_type]
    tokens = _rust_tokens(path.read_text(encoding="utf-8"))
    declarations = [index for index in range(len(tokens) - 1)
                    if tokens[index:index + 2] == ["const", name]]
    if len(declarations) != 1:
        raise ValueError("persistent schema version requires one owner literal declaration")
    start = declarations[0]
    prefix = tokens[:start]
    if prefix.count("{") != prefix.count("}"):
        raise ValueError("persistent schema version must be module-level")
    declaration = tokens[start:start + 7]
    if (len(declaration) != 7 or declaration[:5] != ["const", name, ":", scalar_type, "="]
            or declaration[-1] != ";" or not declaration[5].isascii()
            or not declaration[5].isdigit() or not 1 <= int(declaration[5]) <= maximum):
        raise ValueError(f"persistent schema version must be a positive {scalar_type} literal")
    return int(declaration[5])


def _group_end(tokens: list[str], start: int) -> int:
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack: list[str] = []
    for index in range(start, len(tokens)):
        token = tokens[index]
        if token in pairs:
            stack.append(pairs[token])
        elif token in pairs.values():
            if not stack or stack.pop() != token:
                raise ValueError("mismatched Rust delimiters")
            if not stack:
                return index
    raise ValueError("unclosed Rust delimiters")


def _items(tokens: list[str]) -> list[list[str]]:
    items: list[list[str]] = []
    start = index = 0
    while index < len(tokens):
        if tokens[index] in ("(", "[", "{"):
            index = _group_end(tokens, index)
        elif tokens[index] == ",":
            if start == index:
                raise ValueError("empty Rust argument")
            items.append(tokens[start:index])
            start = index + 1
        index += 1
    if start < len(tokens):
        items.append(tokens[start:])
    return items


def _constructor_arguments(expression: list[str], name: str, bindings: list[str]) -> list[list[str]]:
    if len(expression) == 1 and re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", expression[0]):
        declarations: list[int] = []
        index = 0
        while index < len(bindings):
            if bindings[index:index + 3] == ["let", expression[0], "="]:
                declarations.append(index)
            if bindings[index] in ("(", "[", "{"):
                index = _group_end(bindings, index)
            index += 1
        if len(declarations) != 1:
            raise ValueError("missing or ambiguous migration binding")
        start = declarations[0] + 3
        end = start
        while end < len(bindings) and bindings[end] != ";":
            if bindings[end] in ("(", "[", "{"):
                end = _group_end(bindings, end)
            end += 1
        if end == len(bindings):
            raise ValueError("unterminated migration binding")
        expression = bindings[start:end]
    if expression[:4] != [name, "::", "new", "("]:
        raise ValueError("unsupported migration constructor")
    end = _group_end(expression, 3)
    suffix = expression[end + 1:]
    if suffix[:3] == [".", "map_err", "("]:
        suffix = suffix[_group_end(suffix, 2) + 1:]
    if suffix not in ([], ["?"]):
        raise ValueError("unsupported migration constructor suffix")
    return _items(expression[4:end])


def _migration_versions(expression: list[str], bindings: list[str]) -> list[int]:
    if expression[:3] != ["vec", "!", "["] or _group_end(expression, 2) != len(expression) - 1:
        raise ValueError("migration definitions must be an explicit vec")
    versions: list[int] = []
    for entry in _items(expression[3:-1]):
        args = _constructor_arguments(entry, "MigrationDefinition", bindings)
        if len(args) != 2 or len(args[0]) != 1 or not args[0][0].isdigit():
            raise ValueError("migration version must be an integer literal")
        versions.append(int(args[0][0]))
    return versions


def current_migration_version(path: Path, module: str) -> int:
    source = path.read_text(encoding="utf-8")
    source = re.split(
        r"\n#\[cfg\(test\)\]\s*\nmod\s+tests\b",
        source,
        maxsplit=1,
    )[0]
    try:
        tokens = _rust_tokens(source)
        sets = [
            index for index in range(len(tokens) - 3)
            if tokens[index:index + 4] == ["MigrationSet", "::", "new", "("]
        ]
        if len(sets) != 1:
            raise ValueError("expected one owned MigrationSet")
        start = sets[0]
        # The nearest enclosing block owns the local bindings (externalcollection uses these).
        blocks: list[int] = []
        for index, token in enumerate(tokens[:start]):
            if token == "{":
                blocks.append(index)
            elif token == "}":
                blocks.pop()
        if not blocks:
            raise ValueError("migration set must be inside its owner function")
        bindings = tokens[blocks[-1] + 1:start]
        body_end = _group_end(tokens, blocks[-1])
        end = _group_end(tokens, start + 3)
        args = _items(tokens[start + 4:end])
        if len(args) != 2:
            raise ValueError("expected module and current definitions")
        owned_module = _constructor_arguments(args[0], "MigrationModuleId", bindings)
        if owned_module != [[json.dumps(module)]]:
            raise ValueError("owned migration module mismatch")
        versions = _migration_versions(args[1], bindings)
        suffix = tokens[end + 1:body_end]
        historical: list[int] = []
        if suffix[:3] == [".", "and_then", "("]:
            close = _group_end(suffix, 2)
            closure = suffix[3:close]
            if (len(closure) < 8 or closure[:1] != ["|"] or closure[2:3] != ["|"]
                    or not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", closure[1])
                    or closure[3:7] != [closure[1], ".", "with_compatible_applied_definitions", "("]
                    or _group_end(closure, 6) != len(closure) - 1):
                raise ValueError("unsupported migration compatibility declaration")
            historical = _migration_versions(closure[7:-1], bindings)
            suffix = suffix[close + 1:]
        if suffix[:3] == [".", "map_err", "("]:
            suffix = suffix[_group_end(suffix, 2) + 1:]
        # Server attaches preparation hooks after unwrapping the current set.
        # Hooks do not supply current or compatible migration definitions.
        if suffix[:4] == ["?", ".", "with_apply_hooks", "("]:
            suffix = suffix[_group_end(suffix, 3) + 1:]
        if suffix:
            raise ValueError("unsupported owned migration set suffix")
        definition_count = sum(
            tokens[index:index + 4] == ["MigrationDefinition", "::", "new", "("]
            for index in range(len(tokens) - 3)
        )
        if definition_count != len(versions) + len(historical):
            raise ValueError("unaccounted migration definitions")
        if len(historical) != len(set(historical)) or any(version not in versions for version in historical):
            raise ValueError("invalid historical migration versions")
    except (ValueError, IndexError) as error:
        raise RuntimeError(f"could not locate owned migration set {module} in {path}: {error}") from error
    if not versions or versions != list(range(1, len(versions) + 1)):
        raise RuntimeError(f"migration versions must be contiguous for {module}")
    return len(versions)


CATALOG_PROFILE = "persistent-owners-20261026"
CATALOG_ROOTS = {
    "DATA": "whole_data", "IDENTITY": "whole_data", "WORKSPACE": "whole_data",
    "BEICHEN": "whole_data", "WORKBENCH": "whole_data", "SYSTEM": "whole_data",
    "INSTALLATION": "maintenance_control", "RESOURCE_DATA": "external_preserve",
    "WEBVIEW": "external_preserve", "APP_LOCAL": "external_preserve",
    "USER_ORIGINALS": "external_preserve", "OS_PROTECTED": "os_protected_store",
    "OWNER_INJECTED": "external_preserve", "MAINTENANCE_BACKUP": "external_preserve",
    "MANAGED_INSTALLATION": "external_preserve",
}
CATALOG_SCOPES = {"data_root", "person", "workspace", "identity_sidecar", "instance",
                  "member_projection", "system", "portable", "os_user", "webview_origin", "app_local", "installation"}
CATALOG_PRESERVATION = {"authoritative", "pending_responsibility", "portable_import",
                        "opaque_authority", "derived_with_authority", "historical_readonly"}
TAURI_PERSISTENCE_PATH = "apps/yichen-desktop/src-tauri/tauri.conf.json"
TAURI_PERSISTENCE_SELECTOR = "json:tauri-config-without-release-version"
CATALOG_SOURCE_SELECTOR = re.compile(
    r"(?:rust:(?:module|(?:const|definition|struct|enum|fn|impl):[A-Za-z_][A-Za-z_0-9]*|items:[A-Za-z_][A-Za-z_0-9.,]*)|"
    r"python:(?:module|(?:class|function|assignment|definition):[A-Za-z_][A-Za-z_0-9]*|items:[A-Za-z_][A-Za-z_0-9.,]*|"
    r"literal-field:[A-Za-z_][A-Za-z_0-9]*\.[A-Za-z_][A-Za-z_0-9]*)|"
    r"typescript:(?:module|(?:declaration|literal):[A-Za-z_$][A-Za-z0-9_$]*|items:[A-Za-z_$][A-Za-z0-9_$,]*)|"
    r"json:(?:document|tauri-config-without-release-version)|sql:document)"
)
CATALOG_ID = re.compile(r"[a-z][a-z0-9_.-]{0,127}")
CATALOG_PLACEHOLDERS = {"person", "workspace", "member_hex", "instance_digest", "component", "file", "hash",
                        "binding", "owner", "session", "provider", "id", "storage_key", "filename", "account",
                        "credential_id", "credential_revision", "owner_sha256", "binding_sha256", "namespace"}
CATALOG_NAMESPACE_PATHS = {
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json",
}


def _catalog_require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(f"persistent catalog {message}")


def _bounded_text(value: object, maximum: int) -> bool:
    return isinstance(value, str) and 0 < len(value.encode("utf-8")) <= maximum


def _exact_object(value: object, fields: set[str], label: str) -> dict:
    _catalog_require(isinstance(value, dict) and set(value) == fields, f"invalid {label} fields")
    return value


def _sorted_strings(value: object, *, nonempty: bool = True) -> bool:
    return (isinstance(value, list) and (bool(value) or not nonempty)
            and all(isinstance(item, str) and bool(item) for item in value)
            and value == sorted(set(value)))


def _catalog_path(value: object) -> bool:
    if not _bounded_text(value, 512) or any(char in value for char in "\\:\0*?<>|"):
        return False
    if value.startswith("/") or any(part in {"", ".", ".."} for part in value.split("/")):
        return False
    placeholders = re.findall(r"\{([^{}]*)\}", value)
    return (all(item in CATALOG_PLACEHOLDERS for item in placeholders)
            and ("namespace" not in placeholders or value in CATALOG_NAMESPACE_PATHS)
            and "{" not in re.sub(r"\{[^{}]*\}", "", value) and "}" not in re.sub(r"\{[^{}]*\}", "", value))


def _source_path(value: object) -> bool:
    return (isinstance(value, str) and _catalog_path(value) and "{" not in value
            and value.split("/")[0] in {"architecture", "apps", "crates", "core", "components"}
            and not {"tests", "fixtures", "data", "runtime_state", "node_modules", "target"} & set(value.split("/")))


def _format_sources(value: dict, sources: dict[str, dict], depth: int = 0) -> set[str]:
    _catalog_require(depth < 8 and isinstance(value, dict), "invalid nested format")
    kind = value.get("kind")
    if kind in {"integer", "literal"}:
        _exact_object(value, {"kind", "read_versions", "write_versions", "source_bindings"}, "version descriptor")
        scalar_type = int if kind == "integer" else str
        reads, writes = value["read_versions"], value["write_versions"]
        for versions in (reads, writes):
            _catalog_require(isinstance(versions, list) and bool(versions)
                and all(type(item) is scalar_type and (1 <= item <= 2**32 - 1 if scalar_type is int else _bounded_text(item, 128))
                        for item in versions)
                and versions == sorted(set(versions)), "invalid typed version set")
        _catalog_require(set(writes) <= set(reads), "writer versions must be readable")
        refs = value["source_bindings"]
        _catalog_require(_sorted_strings(refs) and set(refs) <= sources.keys(), "missing format source")
        literal_values = [sources[ref]["value"] for ref in refs if "value" in sources[ref]]
        for literal in literal_values:
            values = literal if isinstance(literal, list) else [literal]
            _catalog_require(all(type(item) is scalar_type and item in reads for item in values), "version source has different scalar or accepted set")
        return set(refs)
    if kind == "tuple":
        _exact_object(value, {"kind", "fields"}, "tuple descriptor")
        fields = value["fields"]
        _catalog_require(isinstance(fields, list) and bool(fields), "empty format tuple")
        names = []
        refs: set[str] = set()
        for field in fields:
            _exact_object(field, {"name", "descriptor"}, "tuple field")
            _catalog_require(isinstance(field["name"], str) and CATALOG_ID.fullmatch(field["name"]) is not None, "invalid tuple field name")
            names.append(field["name"])
            refs |= _format_sources(field["descriptor"], sources, depth + 1)
        _catalog_require(names == sorted(set(names)), "tuple fields must be sorted unique")
        return refs
    if kind == "external_format":
        _exact_object(value, {"kind", "name"}, "external format")
        _catalog_require(_bounded_text(value["name"], 128), "invalid external format")
        return set()
    _catalog_require(kind in {"unversioned_codec", "opaque_bytes"}, "unknown format kind")
    _exact_object(value, {"kind"}, "unversioned format")
    return set()


def validate_persistent_catalog(value: object, *, reference: dict | None = None) -> dict:
    """Validate declarations only. This never opens a user store or executes an owner."""
    catalog = _exact_object(value, {"schema_version", "product", "coverage_profile", "roots", "source_bindings", "owners"}, "catalog")
    _catalog_require(type(catalog["schema_version"]) is int and catalog["schema_version"] == 1
        and catalog["product"] == "yichen" and catalog["coverage_profile"] == CATALOG_PROFILE, "unsupported profile")
    bindings = catalog["source_bindings"]
    _catalog_require(isinstance(bindings, list) and 0 < len(bindings) <= 2048, "invalid source bindings")
    sources: dict[str, dict] = {}
    identities = []
    for binding in bindings:
        _catalog_require(isinstance(binding, dict) and set(binding) in ({"source_id", "path", "selector", "sha256"},
            {"source_id", "path", "selector", "sha256", "value"}), "invalid source binding fields")
        identifier = binding["source_id"]
        _catalog_require(isinstance(identifier, str) and CATALOG_ID.fullmatch(identifier) is not None
            and _source_path(binding["path"]) and isinstance(binding["selector"], str)
            and CATALOG_SOURCE_SELECTOR.fullmatch(binding["selector"]) is not None
            and isinstance(binding["sha256"], str) and re.fullmatch(r"[a-f0-9]{64}", binding["sha256"]) is not None,
            "invalid source selector or path")
        _catalog_require(binding["selector"] != TAURI_PERSISTENCE_SELECTOR
            or (identifier == "s0005" and binding["path"] == TAURI_PERSISTENCE_PATH),
            "Tauri release version projection is limited to its audited construction source")
        if "value" in binding:
            values = binding["value"] if isinstance(binding["value"], list) else [binding["value"]]
            _catalog_require(bool(values) and all(type(item) in {int, str} and (1 <= item <= 2**32 - 1 if type(item) is int else _bounded_text(item, 128))
                for item in values) and len({type(item) for item in values}) == 1, "invalid literal source value")
        identities.append(identifier)
        sources[identifier] = binding
    _catalog_require(identities == sorted(set(identities)), "source bindings must be sorted unique")
    used_sources: set[str] = set()
    def refs(items: object, label: str, *, nonempty: bool = True) -> None:
        _catalog_require(_sorted_strings(items, nonempty=nonempty) and set(items) <= sources.keys(), f"invalid {label} source references")
        used_sources.update(items)
    roots = catalog["roots"]
    _catalog_require(isinstance(roots, list), "roots must be a list")
    root_ids = []
    for root in roots:
        _exact_object(root, {"root_id", "backup_scope", "path_template", "construction_sources"}, "root")
        identifier = root["root_id"]
        _catalog_require(identifier in CATALOG_ROOTS and root["backup_scope"] == CATALOG_ROOTS[identifier]
            and _catalog_path(root["path_template"]), "invalid root or backup scope")
        root_ids.append(identifier)
        refs(root["construction_sources"], "root construction")
    _catalog_require(root_ids == sorted(CATALOG_ROOTS), "requires every sorted unique physical root")
    owners = catalog["owners"]
    _catalog_require(isinstance(owners, list) and 0 < len(owners) <= 256, "invalid owners")
    owner_ids, leaf_contracts, all_dependencies = [], {}, []
    for owner in owners:
        _exact_object(owner, {"owner", "leaves"}, "owner")
        owner_id, leaves = owner["owner"], owner["leaves"]
        _catalog_require(isinstance(owner_id, str) and CATALOG_ID.fullmatch(owner_id) is not None
            and isinstance(leaves, list) and 0 < len(leaves) <= 256, "invalid owner identity or leaves")
        owner_ids.append(owner_id)
        leaf_ids = []
        for leaf in leaves:
            _exact_object(leaf, {"leaf_id", "parent", "root_binding", "scope_binding", "writer_bindings", "reader_bindings",
                "format_descriptor", "codec_bindings", "dependencies", "preservation", "probe_binding", "admission_status"}, "leaf")
            identifier = leaf["leaf_id"]
            _catalog_require(isinstance(identifier, str) and CATALOG_ID.fullmatch(identifier) is not None, "invalid leaf identity")
            leaf_ids.append(identifier)
            root = _exact_object(leaf["root_binding"], {"root_id", "paths", "construction_sources"}, "leaf root")
            _catalog_require(root["root_id"] in CATALOG_ROOTS and _sorted_strings(root["paths"])
                and all(_catalog_path(path) for path in root["paths"]), "invalid controlled leaf root path")
            refs(root["construction_sources"], "leaf root")
            _catalog_require(leaf["scope_binding"] in CATALOG_SCOPES and leaf["preservation"] in CATALOG_PRESERVATION,
                "invalid scope or preservation")
            _catalog_require(leaf["admission_status"] in {"same_contract_only", "not_composed"}, "invalid production admission status")
            refs(leaf["writer_bindings"], "writer", nonempty=leaf["preservation"] not in {"portable_import", "historical_readonly"})
            refs(leaf["reader_bindings"], "reader")
            refs(leaf["codec_bindings"], "codec")
            used_sources.update(_format_sources(leaf["format_descriptor"], sources))
            deps = leaf["dependencies"]
            _catalog_require(_sorted_strings(deps, nonempty=False), "dependencies must be sorted unique")
            all_dependencies.extend(deps)
            probe = _exact_object(leaf["probe_binding"], {"reader_bindings", "runtime_status", "gap"}, "probe")
            refs(probe["reader_bindings"], "probe")
            _catalog_require(probe["runtime_status"] == "not_runtime_verified" and _bounded_text(probe["gap"], 512), "catalog cannot claim runtime verification")
            leaf_contracts[f"{owner_id}/{identifier}"] = leaf
        _catalog_require(leaf_ids == sorted(set(leaf_ids)), "leaves must be sorted unique")
        by_id = {leaf["leaf_id"]: leaf for leaf in leaves}
        for leaf in leaves:
            seen = {leaf["leaf_id"]}
            parent = leaf["parent"]
            while parent is not None:
                _catalog_require(isinstance(parent, str) and parent in by_id and parent not in seen, "dangling or cyclic leaf parent")
                seen.add(parent)
                parent = by_id[parent]["parent"]
    _catalog_require(owner_ids == sorted(set(owner_ids)), "owners must be sorted unique")
    for dependency in all_dependencies:
        _catalog_require((dependency.startswith("root:") and dependency[5:] in CATALOG_ROOTS)
            or (dependency.startswith("leaf:") and dependency[5:] in leaf_contracts), "unresolved dependency")
    _catalog_require(used_sources == sources.keys(), "unowned source binding")
    if reference is not None:
        _catalog_require(catalog["roots"] == reference["roots"], "physical root declaration mismatch")
        expected = {f"{owner['owner']}/{leaf['leaf_id']}": leaf for owner in reference["owners"] for leaf in owner["leaves"]}
        _catalog_require(leaf_contracts.keys() == expected.keys(), "incomplete owner or leaf coverage")
        for key, leaf in leaf_contracts.items():
            baseline = expected[key]
            _catalog_require(leaf["root_binding"]["root_id"] == baseline["root_binding"]["root_id"]
                and leaf["scope_binding"] == baseline["scope_binding"] and leaf["parent"] == baseline["parent"]
                and leaf["dependencies"] == baseline["dependencies"] and leaf["admission_status"] == baseline["admission_status"]
                and leaf["preservation"] == baseline["preservation"]
                and leaf["root_binding"] == baseline["root_binding"]
                and _format_shape(leaf["format_descriptor"]) == _format_shape(baseline["format_descriptor"]),
                f"root, parent, typed shape or external dependency mismatch: {key}")
            _catalog_require(all(leaf[field] == baseline[field] for field in ("writer_bindings", "reader_bindings", "codec_bindings"))
                and leaf["probe_binding"]["reader_bindings"] == baseline["probe_binding"]["reader_bindings"]
                and _format_binding_shape(leaf["format_descriptor"]) == _format_binding_shape(baseline["format_descriptor"]),
                f"leaf source binding mismatch: {key}")
        footprint = lambda items: [{key: item[key] for key in ("source_id", "path", "selector", "value") if key in item}
            for item in items]
        _catalog_require(footprint(catalog["source_bindings"]) == footprint(reference["source_bindings"]), "source declaration footprint mismatch")
    return catalog


def _production_rust_tokens(source: str) -> list[str]:
    tokens = _rust_tokens(source)
    marker = ["#", "[", "cfg", "(", "test", ")", "]", "mod", "tests"]
    for index in range(len(tokens) - len(marker) + 1):
        if tokens[index:index + len(marker)] == marker:
            return tokens[:index]
    return tokens


def _rust_constant_dependencies(tokens: list[str], selected: list[str]) -> list[dict]:
    constants: dict[str, list[list[str]]] = {}
    index = 0
    while index < len(tokens) - 2:
        token = tokens[index]
        if token in {"(", "[", "{"}:
            index = _group_end(tokens, index) + 1
            continue
        if (token == "const" and tokens[index + 2] == ":" and tokens[index + 1] != "_"
                and (index == 0 or tokens[index - 1] not in {"<", ","})):
            end = index + 3
            while end < len(tokens) and tokens[end] != ";":
                if tokens[end] in {"(", "[", "{"}:
                    end = _group_end(tokens, end)
                end += 1
            if end == len(tokens):
                raise ValueError("unterminated persistence constant dependency")
            constants.setdefault(tokens[index + 1], []).append(tokens[index:end + 1])
            index = end + 1
            continue
        index += 1
    covered = {selected[index + 1] for index in range(len(selected) - 1) if selected[index] == "const"}
    pending = set(selected) & constants.keys() - covered
    dependencies = {}
    while pending:
        name = min(pending)
        pending.remove(name)
        if name in dependencies:
            continue
        if len(constants[name]) != 1 or len(dependencies) >= 512:
            raise ValueError(f"ambiguous or excessive persistence constant dependency: {name}")
        value = constants[name][0]
        dependencies[name] = value
        pending.update(set(value) & constants.keys() - covered - dependencies.keys())
    return [{"name": name, "tokens": dependencies[name]} for name in sorted(dependencies)]


def _python_constant_dependencies(tree: ast.Module, selected: ast.AST) -> list[dict]:
    constants: dict[str, list[ast.AST]] = {}
    for node in tree.body:
        if isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = node.targets if isinstance(node, ast.Assign) else [node.target]
            for target in targets:
                if isinstance(target, ast.Name) and target.id.isupper():
                    constants.setdefault(target.id, []).append(node)
    covered = set(constants) if selected is tree else set()
    if isinstance(selected, (ast.Assign, ast.AnnAssign)):
        covered.update(target.id for target in (selected.targets if isinstance(selected, ast.Assign) else [selected.target]) if isinstance(target, ast.Name))
    references = lambda node: {item.id for item in ast.walk(node) if isinstance(item, ast.Name) and isinstance(item.ctx, ast.Load)}
    pending = references(selected) & constants.keys() - covered
    dependencies = {}
    while pending:
        name = min(pending)
        pending.remove(name)
        if name in dependencies:
            continue
        if len(constants[name]) != 1 or len(dependencies) >= 512:
            raise ValueError(f"ambiguous or excessive persistence constant dependency: {name}")
        value = constants[name][0]
        dependencies[name] = ast.dump(value, annotate_fields=True, include_attributes=False)
        pending.update(references(value) & constants.keys() - covered - dependencies.keys())
    return [{"name": name, "declaration": dependencies[name]} for name in sorted(dependencies)]


def _source_literal(value: object) -> object:
    values = value if isinstance(value, list) else [value]
    if (not values or len({type(item) for item in values}) != 1
            or not all(type(item) in {int, str} and (1 <= item <= 2**32 - 1 if type(item) is int else _bounded_text(item, 128)) for item in values)):
        raise ValueError("persistence source requires typed string or positive u32 literals")
    return value


def source_snapshot(path: Path, selector: str) -> dict:
    """Finite source snapshots, not imports, compatibility inference or whole-tree hashing."""
    if CATALOG_SOURCE_SELECTOR.fullmatch(selector) is None:
        raise ValueError(f"unsupported persistence selector: {selector}")
    text = path.read_text(encoding="utf-8")
    if len(text.encode("utf-8")) > 4 * 1024 * 1024:
        raise ValueError("persistence source exceeds bound")
    language, kind, *names = selector.split(":")
    result = {}
    if kind == "items":
        items = names[0].split(",")
        if items != sorted(set(items)):
            raise ValueError("persistence item selectors must be sorted unique")
        snapshots = []
        for item in items:
            item_kind, _, name = item.partition(".")
            if language == "python" and item_kind == "method":
                class_name, _, method_name = name.partition(".")
                tree = ast.parse(text)
                classes = [node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == class_name]
                selected = [node for node in classes[0].body if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef))
                    and node.name == method_name] if len(classes) == 1 else []
                if len(selected) != 1:
                    raise ValueError(f"persistence method requires one actual owner: {item}")
                normalized = json.dumps({"node": ast.dump(selected[0], annotate_fields=True, include_attributes=False),
                    "constant_dependencies": _python_constant_dependencies(tree, selected[0])}, sort_keys=True, separators=(",", ":"))
                snapshots.append({"sha256": hashlib.sha256(normalized.encode("utf-8")).hexdigest()})
            else:
                snapshots.append(source_snapshot(path, f"{language}:{item_kind}:{name}"))
        result["sha256"] = hashlib.sha256(json.dumps(snapshots, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
        return result
    if language == "python":
        tree = ast.parse(text)
        selected: ast.AST = tree
        if kind in {"class", "function", "assignment", "definition"}:
            name = names[0]
            matches = [node for node in tree.body if
                (kind == "class" and isinstance(node, ast.ClassDef) and node.name == name)
                or (kind == "function" and isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name == name)
                or (kind in {"assignment", "definition"} and isinstance(node, (ast.Assign, ast.AnnAssign))
                    and any(isinstance(target, ast.Name) and target.id == name for target in
                            (node.targets if isinstance(node, ast.Assign) else [node.target])))]
            if len(matches) != 1:
                raise ValueError(f"persistence selector requires one module-level node: {selector}")
            selected = matches[0]
            if kind == "assignment":
                stores = [node for node in ast.walk(tree) if isinstance(node, ast.Name)
                    and node.id == name and isinstance(node.ctx, ast.Store)]
                if len(stores) != 1 or (isinstance(selected, ast.Assign) and len(selected.targets) != 1):
                    raise ValueError(f"persistence literal requires one actual assignment: {selector}")
                result["value"] = _source_literal(ast.literal_eval(selected.value))
        elif kind == "literal-field":
            class_name, field = names[0].split(".")
            classes = [node for node in tree.body if isinstance(node, ast.ClassDef) and node.name == class_name]
            matches = [node for node in classes[0].body if isinstance(node, ast.AnnAssign)
                and isinstance(node.target, ast.Name) and node.target.id == field] if len(classes) == 1 else []
            if (len(matches) != 1 or not isinstance(matches[0].annotation, ast.Subscript)
                or not isinstance(matches[0].annotation.value, ast.Name) or matches[0].annotation.value.id != "Literal"):
                raise ValueError(f"persistence field requires one Literal annotation: {selector}")
            selected = matches[0]
            value = ast.literal_eval(selected.annotation.slice)
            result["value"] = _source_literal(list(value) if isinstance(value, tuple) else value)
        normalized = json.dumps({"node": ast.dump(selected, annotate_fields=True, include_attributes=False),
            "constant_dependencies": _python_constant_dependencies(tree, selected)}, sort_keys=True, separators=(",", ":"))
    elif language == "rust":
        tokens = _production_rust_tokens(text)
        selected = tokens
        if kind != "module":
            name = names[0]
            starts = []
            depth = 0
            for index in range(len(tokens) - 1):
                if tokens[index] == "}":
                    depth -= 1
                if kind == "impl" and tokens[index] == "impl" and depth == 0:
                    end = index + 1
                    while end < len(tokens) and tokens[end] != "{":
                        end += 1
                    prefix = tokens[index + 1:end]
                    if name in prefix and "for" not in prefix:
                        starts.append(index)
                elif kind != "impl" and tokens[index:index + 2] == ["const" if kind == "definition" else kind, name]:
                    starts.append(index)
                if tokens[index] == "{":
                    depth += 1
            if len(starts) != 1:
                raise ValueError(f"persistence selector requires one production item: {selector}")
            start = starts[0]
            end = start + 2
            while end < len(tokens) and tokens[end] not in {"{", ";"}:
                if tokens[end] in {"(", "["}:
                    end = _group_end(tokens, end)
                end += 1
            if end == len(tokens):
                raise ValueError(f"unsupported Rust persistence item: {selector}")
            if tokens[end] == "{":
                end = _group_end(tokens, end)
            prefix = start
            if kind in {"struct", "enum", "impl"}:
                while prefix > 0 and tokens[prefix - 1] not in {";", "}"}:
                    prefix -= 1
            selected = tokens[prefix:end + 1]
            if kind == "const":
                literal = selected[selected.index("=") + 1:-1]
                if len(literal) != 1:
                    raise ValueError(f"persistence const is not one actual literal: {selector}")
                if re.fullmatch(r"[1-9][0-9]*", literal[0]):
                    result["value"] = int(literal[0])
                elif literal[0].startswith('"'):
                    result["value"] = json.loads(literal[0])
                else:
                    raise ValueError(f"unsupported persistence const literal: {selector}")
        dependencies = _rust_constant_dependencies(tokens, selected)
        input_tokens = [selected, *(dependency["tokens"] for dependency in dependencies)]
        included = []
        for input_tokens_part in input_tokens:
            for index in range(len(input_tokens_part) - 4):
                if input_tokens_part[index:index + 3] != ["include_str", "!", "("]:
                    continue
                if input_tokens_part[index + 4] != ")" or not input_tokens_part[index + 3].startswith('"'):
                    raise ValueError("persistence include_str requires an explicit relative source literal")
                relative = json.loads(input_tokens_part[index + 3])
                included_path = (path.parent / relative).resolve()
                if (not included_path.is_relative_to(ROOT) or included_path.suffix != ".sql"
                        or not _source_path(included_path.relative_to(ROOT).as_posix())):
                    raise ValueError("persistence include_str must be an explicit workspace SQL source")
                included.append({"path": relative, "ddl": included_path.read_text(encoding="utf-8").replace("\r\n", "\n")})
        normalized = json.dumps({"tokens": selected, "constant_dependencies": dependencies, "included_sql": included}, separators=(",", ":"), ensure_ascii=False)
    elif language == "json":
        document = json.loads(text)
        if selector == TAURI_PERSISTENCE_SELECTOR:
            if (path.parts[-4:] != tuple(TAURI_PERSISTENCE_PATH.split("/"))
                    or not isinstance(document, dict) or not _bounded_text(document.get("version"), 128)):
                raise ValueError("Tauri persistence projection requires its audited path and explicit release version")
            # Only product release metadata is excluded; every origin/profile/configuration field remains bound.
            document = {key: value for key, value in document.items() if key != "version"}
        normalized = json.dumps(document, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    elif language == "sql":
        # SQL sources are explicit DDL files; quoted contents remain byte-sensitive.
        normalized = text.replace("\r\n", "\n")
    else:
        raise ValueError("TypeScript source requires the AST batch reader")
    result["sha256"] = hashlib.sha256(normalized.encode("utf-8")).hexdigest()
    return result


def catalog_source_snapshots(catalog: dict, root: Path = ROOT) -> dict[str, dict]:
    sources = catalog["source_bindings"]
    results = {}
    typescript = []
    for binding in sources:
        if binding["selector"].startswith("typescript:"):
            typescript.append(binding)
        else:
            results[binding["source_id"]] = source_snapshot(root / binding["path"], binding["selector"])
    if typescript:
        bundled_node = ROOT / "var/build-tools/node-v24.22.1-win-x64/node.exe"
        node = str(bundled_node) if bundled_node.is_file() else shutil.which("node")
        if node is None:
            raise ValueError("TypeScript persistence sources require the prepared Node runtime")
        request = [{"path": str(root / binding["path"]), "selector": binding["selector"]} for binding in typescript]
        completed = subprocess.run([node, str(TS_VERSION_READER), "--catalog-bindings"], cwd=ROOT,
            input=json.dumps(request), capture_output=True, text=True, check=False, timeout=60)
        if completed.returncode != 0:
            raise ValueError(f"TypeScript persistence source selector failed: {completed.stderr[-1000:]}")
        selected = json.loads(completed.stdout)
        if not isinstance(selected, list) or len(selected) != len(typescript):
            raise ValueError("TypeScript persistence source result mismatch")
        results.update({binding["source_id"]: value for binding, value in zip(typescript, selected)})
    return results


def persistent_catalog_failures() -> list[str]:
    try:
        catalog = validate_persistent_catalog(json.loads(PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8")))
        validate_catalog_coverage(catalog)
        inactive_failures = uncomposed_codec_admission_failures(catalog)
        if inactive_failures:
            return inactive_failures
        actual = catalog_source_snapshots(catalog)
        for binding in catalog["source_bindings"]:
            expected = {key: binding[key] for key in ("sha256", "value") if key in binding}
            if actual[binding["source_id"]] != expected:
                raise ValueError(f"persistent catalog source codec changed: {binding['source_id']} ({binding['path']} {binding['selector']})")
        return []
    except (OSError, ValueError, SyntaxError, subprocess.SubprocessError) as error:
        return [f"persistent owner catalog unavailable or invalid: {error}"]


def uncomposed_codec_admission_failures(catalog: dict, source_root: Path | None = None) -> list[str]:
    """Guard the known tool-local gap, not an inferred inventory of arbitrary new writers."""
    leaf = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.settings"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "vision")
    if leaf["admission_status"] != "not_composed":
        return ["persistent catalog vision composition needs an explicit owner/root admission review"]
    root = source_root or ROOT
    production = root / "core/beichen_hub"
    if not production.is_dir():
        return ["persistent catalog vision production source is unavailable"]
    declarations = {"core/beichen_hub/tools/vision_control/settings.py", "core/beichen_hub/tools/vision_control/__init__.py"}
    failures = []
    for path in sorted(production.rglob("*.py")):
        relative = path.relative_to(root).as_posix()
        if relative in declarations or {"tests", "fixtures", "runtime_state", ".runtime", "__pycache__"} & set(path.relative_to(production).parts):
            continue
        if not path.resolve().is_relative_to(production.resolve()) or path.is_symlink():
            return ["persistent catalog redirected vision composition source"]
        tree = ast.parse(path.read_text(encoding="utf-8"))
        aliases = {"VisionControlSettingsStore"}
        for node in ast.walk(tree):
            if isinstance(node, ast.ImportFrom):
                aliases.update(alias.asname or alias.name for alias in node.names if alias.name == "VisionControlSettingsStore")
        references = [node for node in ast.walk(tree) if
            (isinstance(node, ast.Name) and isinstance(node.ctx, ast.Load) and node.id in aliases)
            or (isinstance(node, ast.Attribute) and node.attr == "VisionControlSettingsStore")
            or (isinstance(node, ast.Constant) and node.value == "VisionControlSettingsStore")]
        if references:
            failures.append(f"persistent catalog not_composed vision tool-local writer became reachable: {relative}:{references[0].lineno}; owner root routing/conversion review required")
    return failures


# Audited producer footprint. Adding/removing a codec requires an explicit owner review,
# not refreshing digests or relabeling an unversioned payload.
_CATALOG_REQUIRED_LEAVES = """beichen.conversation_history/beichen|BEICHEN|identity_sidecar|-||s0078|unversioned_codec|same_contract_only|runtime_state/beichen_hub/conversation_history.sqlite3|s0078|s0078|s0078|unversioned_codec|pending_responsibility|s0078
beichen.conversation_history/framework|BEICHEN|identity_sidecar|-||s0078|unversioned_codec|same_contract_only|runtime_state/beichen_hub/framework_conversation_history.sqlite3|s0078|s0078|s0078|unversioned_codec|pending_responsibility|s0078
beichen.data_chart/source-files|BEICHEN|identity_sidecar|source-manifest|leaf:beichen.data_chart/source-manifest|s0262,s0263|opaque_bytes|same_contract_only|artifacts/data-chart/{hash}/disclosure.jsonl,artifacts/data-chart/{hash}/outputs/{session}/{file},artifacts/data-chart/{hash}/sessions/{session}.json,artifacts/data-chart/{hash}/sources/{hash}.json|s0262,s0263|s0262,s0263|s0262,s0263|opaque_bytes|pending_responsibility|s0262,s0263
beichen.data_chart/source-manifest|BEICHEN|identity_sidecar|-|leaf:yichen.transfer/submitted-media|s0262,s0263|integer|same_contract_only|artifacts/data-chart/{hash}/.chart-sources.v1.json|s0262,s0263|s0262,s0263|s0262,s0263|integer[s0262]|pending_responsibility|s0262,s0263
beichen.design/workspace-layout|BEICHEN|identity_sidecar|-||s0140|integer|same_contract_only|runtime_state/beichen_hub/xingshi_design_workspace.json|s0140|s0140|s0140|integer[s0140]|authoritative|s0140
beichen.documents/ordinary-text|BEICHEN|identity_sidecar|-||s0250,s0251,s0252|external_format|same_contract_only|documents/{file}|s0250,s0251|s0250,s0251|s0250,s0251|external_format|opaque_authority|s0247,s0250,s0252,s0253
beichen.evidence/full-trace|BEICHEN|identity_sidecar|-||s0211,s0212|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/{file}|s0211,s0212|s0211,s0212|s0211,s0212|integer[s0211]|derived_with_authority|s0211,s0212
beichen.experience/journal|BEICHEN|identity_sidecar|-||s0048,s0050,s0051,s0227,s0228|integer|same_contract_only|runtime_state/beichen_hub/experience_journal.sqlite3|s0048,s0050,s0051,s0227,s0228|s0048,s0050,s0051,s0227,s0228|s0048,s0050,s0051,s0227,s0228|integer[s0048,s0049]|authoritative|s0048,s0050,s0051
beichen.experience/shutdown-proof|BEICHEN|identity_sidecar|journal||s0051|literal|same_contract_only|runtime_state/beichen_hub/experience_journal.sqlite3.shutdown.json|s0051|s0051|s0051|literal[s0051]|pending_responsibility|s0051
beichen.formal_artifact/lifecycle|BEICHEN|identity_sidecar|-||s0091|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/formal_analysis/lifecycle.sqlite3|s0091|s0091|s0091|integer[s0091]|pending_responsibility|s0091
beichen.formal_artifact/reading-index|BEICHEN|identity_sidecar|-|leaf:beichen.formal_artifact/lifecycle,leaf:beichen.formal_artifact/tool-results|s0093|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/formal_analysis/reading_indexes/{file}|s0093|s0093|s0093|integer[s0093,s0094]|derived_with_authority|s0093
beichen.formal_artifact/tool-results|BEICHEN|identity_sidecar|-|leaf:beichen.formal_artifact/lifecycle|s0092|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/formal_analysis/tool_results/{file}|s0092|s0092|s0092|integer[s0092]|authoritative|s0092
beichen.governance/pending-credential-retirements|BEICHEN|identity_sidecar|-|leaf:beichen.governance/protected-credential-and-signer,leaf:yichen.identity/device|s0294,s0297,s0298|integer|same_contract_only|runtime_state/beichen_hub/governance/credential-retirements/{id}/pending-credentials.v1.json|s0294,s0297|s0294,s0297,s0298|s0294,s0297,s0298|integer[s0295]|pending_responsibility|s0001,s0296
beichen.governance/protected-credential-and-signer|OS_PROTECTED|os_user|-|leaf:yichen.identity/device|s0025|integer|same_contract_only|beichen.governance.receiptsigner.v1,beichengovernance.{credential_id}.{credential_revision}|s0025|s0025|s0025|integer[s0025]|authoritative|s0025
beichen.memes/catalog-and-json|BEICHEN|identity_sidecar|-|leaf:beichen.memes/materials|s0071|tuple(database:integer,json:unversioned_codec)|same_contract_only|meme_library/catalog.sqlite3|s0071|s0071|s0071|tuple(database:integer[s0303],json:unversioned_codec)|authoritative|s0071
beichen.memes/materials|BEICHEN|identity_sidecar|-||s0071|opaque_bytes|same_contract_only|meme_library/originals/{file},meme_library/outgoing/{file},meme_library/small/{file}|s0071|s0071|s0071|opaque_bytes|pending_responsibility|s0071
beichen.multimedia/materials|BEICHEN|identity_sidecar|record|leaf:beichen.multimedia/record|s0304,s0305,s0307,s0308|opaque_bytes|same_contract_only|runtime_state/beichen_hub/multimedia_cache/media_{id}/captions.txt,runtime_state/beichen_hub/multimedia_cache/media_{id}/frame-{hash}.png,runtime_state/beichen_hub/multimedia_cache/media_{id}/platform-video.media,runtime_state/beichen_hub/multimedia_cache/media_{id}/provided-captions.txt,runtime_state/beichen_hub/multimedia_cache/media_{id}/source.media,runtime_state/beichen_hub/multimedia_cache/media_{id}/stt-block.wav|s0305,s0307|s0305,s0307|s0304,s0305,s0307|opaque_bytes|pending_responsibility|s0247,s0304,s0305,s0306
beichen.multimedia/record|BEICHEN|identity_sidecar|-||s0304,s0305,s0307,s0308|unversioned_codec|same_contract_only|runtime_state/beichen_hub/multimedia_cache/media_{id}/record.json,runtime_state/beichen_hub/multimedia_cache/media_{id}/record.tmp|s0304,s0305|s0304,s0305|s0304,s0305|unversioned_codec|pending_responsibility|s0247,s0304,s0305,s0306
beichen.native_dialogue/ingress|DATA|data_root|-||s0079|integer|same_contract_only|runtime_state/beichen_hub/desktop_conversation_ingress.json|s0079|s0079|s0079|integer[s0079]|pending_responsibility|s0079
beichen.native_dialogue/repair-evidence|DATA|data_root|-||s0080|integer|same_contract_only|runtime_state/beichen_hub/repair_conversation_evidence.json|s0080|s0080|s0080|integer[s0080]|pending_responsibility|s0080
beichen.native_dialogue/terminal-inbox|DATA|data_root|-||s0080|integer|same_contract_only|runtime_state/beichen_hub/terminal_inbox.json|s0080|s0080|s0080|integer[s0080]|pending_responsibility|s0080
beichen.notebook_v3/delta|BEICHEN|identity_sidecar|sqlite||s0052|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/{file}|s0052|s0052|s0052|integer[s0052]|pending_responsibility|s0052
beichen.notebook_v3/sqlite|BEICHEN|identity_sidecar|-||s0052|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/notebook.sqlite3|s0052|s0052|s0052|integer[s0052,s0053]|authoritative|s0052
beichen.recovery/cognition-cache|BEICHEN|identity_sidecar|-||s0082|tuple(contract:literal,database:unversioned_codec)|same_contract_only|runtime_state/beichen_hub/recovery/cognition_recovery_cache.sqlite3|s0082|s0082|s0082|tuple(contract:literal[s0082],database:unversioned_codec)|pending_responsibility|s0082
beichen.recovery/health-and-offline-fence|SYSTEM|system|-||s0085|tuple(health:integer,offline_fence:integer)|same_contract_only|xingshi-formal/{file}|s0085|s0085|s0085|tuple(health:integer[s0085],offline_fence:integer[s0085])|pending_responsibility|s0085
beichen.recovery/repair-channel|BEICHEN|identity_sidecar|-|root:OS_PROTECTED|s0086|tuple(configuration_snapshot:literal,guidance_receipt:integer,incident_context:unversioned_codec)|same_contract_only|{file}|s0086|s0086|s0086|tuple(configuration_snapshot:literal[s0086],guidance_receipt:integer[s0086],incident_context:unversioned_codec)|pending_responsibility|s0086
beichen.recovery/supervisor|DATA|data_root|-||s0084|integer|same_contract_only|sidecars/beichen-control/{person}/{file}|s0084|s0084|s0084|integer[s0084]|pending_responsibility|s0084
beichen.recovery/task-boundary|BEICHEN|identity_sidecar|-||s0083|tuple(database:unversioned_codec,row_phase:integer)|same_contract_only|runtime_state/beichen_hub/xingshi_boundary_pending.sqlite3|s0083|s0083|s0083|tuple(database:unversioned_codec,row_phase:integer[s0083])|pending_responsibility|s0083
beichen.runtime_state/sqlite|BEICHEN|identity_sidecar|-||s0045,s0047|integer|same_contract_only|runtime_state/{file}|s0045,s0047|s0045,s0047|s0045,s0047|integer[s0045,s0046]|pending_responsibility|s0045,s0047
beichen.sequence/author-lifecycle|BEICHEN|identity_sidecar|-||s0066|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_standard_author/{file}|s0066|s0066|s0066|unversioned_codec|pending_responsibility|s0066
beichen.sequence/author-registration|BEICHEN|identity_sidecar|-||s0065|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_standard_author/{file}|s0065|s0065|s0065|unversioned_codec|pending_responsibility|s0065
beichen.sequence/immutable-packages|BEICHEN|identity_sidecar|-|leaf:beichen.sequence/author-registration|s0065,s0068,s0231|tuple(manifest:integer,schema:literal)|same_contract_only|runtime_state/beichen_hub/sequence_standard_author/{id}/{file}|s0065,s0068,s0231|s0065,s0068,s0231|s0065,s0068,s0231|tuple(manifest:integer[s0068],schema:literal[s0068])|authoritative|s0065,s0068
beichen.sequence/interface-library|BEICHEN|identity_sidecar|-||s0232|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_protocol_interfaces.json|s0232|s0232|s0232|unversioned_codec|authoritative|s0232
beichen.sequence/invocation-journal|BEICHEN|identity_sidecar|-||s0067|unversioned_codec|same_contract_only|runtime_state/beichen_hub/{file}|s0067|s0067|s0067|unversioned_codec|pending_responsibility|s0067
beichen.settings/automation|BEICHEN|identity_sidecar|-||s0059|unversioned_codec|same_contract_only|runtime_state/beichen_hub/automation_settings.json|s0059|s0059|s0059|unversioned_codec|authoritative|s0059
beichen.settings/framework|BEICHEN|identity_sidecar|-||s0062|unversioned_codec|same_contract_only|runtime_state/beichen_hub/framework_settings.json|s0062|s0062|s0062|unversioned_codec|authoritative|s0062
beichen.settings/hub|BEICHEN|identity_sidecar|-||s0058|unversioned_codec|same_contract_only|runtime_state/beichen_hub/hub_settings.json|s0058|s0058|s0058|unversioned_codec|authoritative|s0058
beichen.settings/model-roles|BEICHEN|identity_sidecar|-||s0061|unversioned_codec|same_contract_only|runtime_state/beichen_hub/native_frontend.json|s0061|s0061|s0061|unversioned_codec|authoritative|s0061
beichen.settings/napcat|BEICHEN|identity_sidecar|-||s0054,s0063|literal|same_contract_only|runtime_state/beichen_hub/napcat_qq_settings.json|s0054,s0063|s0054,s0063|s0054,s0063|literal[s0054]|authoritative|s0054,s0063
beichen.settings/native-frontend|BEICHEN|identity_sidecar|model-roles||s0060|unversioned_codec|same_contract_only|runtime_state/beichen_hub/native_frontend.json|s0060|s0060|s0060|unversioned_codec|authoritative|s0060
beichen.settings/persona|BEICHEN|identity_sidecar|-||s0054,s0055|literal|same_contract_only|runtime_state/beichen_hub/beichen_persona.json,runtime_state/beichen_hub/beichen_persona.previous-1.json,runtime_state/beichen_hub/beichen_persona.previous-2.json|s0054,s0055|s0054,s0055|s0054,s0055|literal[s0054]|authoritative|s0054,s0055
beichen.settings/personality-model|BEICHEN|identity_sidecar|-||s0056|literal|same_contract_only|runtime_state/beichen_hub/personality_model.json|s0056|s0056|s0056|literal[s0056,s0057]|authoritative|s0056
beichen.settings/search-channels|BEICHEN|identity_sidecar|-||s0248|literal|same_contract_only|runtime_state/beichen_hub/search_channels.json|s0248|s0248|s0248|literal[s0249]|authoritative|s0247,s0248
beichen.settings/vision|OWNER_INJECTED|portable|-|root:OWNER_INJECTED|s0064|integer|not_composed|vision-control/.runtime/settings.json|s0064|s0064|s0064|integer[s0064]|authoritative|s0226
beichen.tools/registration-and-packages|BEICHEN|identity_sidecar|-||s0069,s0229,s0230|tuple(database:unversioned_codec,manifest:integer,schema:literal)|same_contract_only|runtime_state/beichen_hub/tool_packages/{file}|s0069,s0229,s0230|s0069,s0229,s0230|s0069,s0229,s0230|tuple(database:unversioned_codec,manifest:integer[s0069],schema:literal[s0069])|pending_responsibility|s0069
beichen.workbench_delivery/sqlite|DATA|data_root|-||s0081|unversioned_codec|same_contract_only|runtime_state/beichen_hub/workbench_deliveries.sqlite3|s0081|s0081|s0081|unversioned_codec|pending_responsibility|s0081
yichen.ai_avatar/avatar-settings|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0204|unversioned_codec|same_contract_only|localStorage/ai-avatar/{id}|s0204|s0204|s0204|unversioned_codec|authoritative|s0204
yichen.annotations/body|IDENTITY|person|-||s0128,s0244|integer|same_contract_only|annotations/{component}/{id}.v1.json|s0128,s0244|s0128,s0244|s0128,s0244|integer[s0246]|pending_responsibility|s0128
yichen.annotations/local-object|IDENTITY|person|-||s0128,s0243,s0244,s0245|integer|same_contract_only|annotations/{component}/objects/{hash}.v1.json|s0243,s0244|s0128,s0243,s0244,s0245|s0128,s0243,s0244,s0245|integer[s0246]|pending_responsibility|s0128,s0243,s0245
yichen.browser_service/artifacts|IDENTITY|person|-|root:WEBVIEW|s0134|integer|same_contract_only|browser-service/{file}|s0134|s0134|s0134|integer[s0134]|pending_responsibility|s0134
yichen.browser_service/operations|IDENTITY|person|-|root:WEBVIEW|s0133|integer|same_contract_only|browser-service/operations-v2/{file}|s0133|s0133|s0133|integer[s0133]|pending_responsibility|s0133
yichen.browser_service/recipes|IDENTITY|person|-|root:WEBVIEW|s0132|integer|same_contract_only|browser-service/managed-recipes.v1.json|s0132|s0132|s0132|integer[s0132]|pending_responsibility|s0132
yichen.browser_service/settings|IDENTITY|person|-|root:WEBVIEW|s0131|integer|same_contract_only|browser-service/site-ai-policy.json|s0131|s0131|s0131|integer[s0131]|pending_responsibility|s0131
yichen.component_instance/browser-profile|DATA|instance|-|leaf:yichen.component_instance/profile-registration,leaf:yichen.component_instance/profile-release|s0259,s0287,s0290,s0291,s0292,s0293|external_format|same_contract_only|module-staging/component-realms/managed-v1/local-{id}/{file}|s0291,s0293|s0259,s0287,s0290,s0291,s0292|s0259,s0287,s0290,s0291,s0292|external_format|pending_responsibility|s0286,s0287,s0290,s0291,s0293
yichen.component_instance/metadata|IDENTITY|instance|-||s0156,s0216,s0217|integer|same_contract_only|components/instances-v2.json,components/instances-v2.recovery.json|s0156,s0216,s0217|s0156,s0216,s0217|s0156,s0216,s0217|integer[s0156,s0157]|authoritative|s0156
yichen.component_instance/profile-registration|DATA|instance|-||s0287,s0290,s0291,s0293|literal|same_contract_only|module-staging/component-realms/managed-v1/local-{id}.registration-v1.json|s0287,s0290,s0291,s0293|s0287,s0291|s0287,s0290,s0291|literal[s0288]|pending_responsibility|s0286,s0287,s0290
yichen.component_instance/profile-release|DATA|instance|-|leaf:yichen.component_instance/profile-registration|s0259,s0287,s0290,s0291,s0292|literal|same_contract_only|module-staging/component-realms/managed-v1/local-{id}.release-v1.json|s0287,s0290,s0291,s0292|s0259,s0287,s0291|s0287,s0290,s0291,s0292|literal[s0289]|pending_responsibility|s0286,s0287,s0290
yichen.component_user_data/atomic-replacement|IDENTITY|instance|local-raw-files||s0151|opaque_bytes|same_contract_only|component-user-data/{component}/__yichen_backup_{id}.tmp,component-user-data/{component}/__yichen_write_{id}.tmp,component-user-data/{component}/{file}/__yichen_backup_{id}.tmp,component-user-data/{component}/{file}/__yichen_write_{id}.tmp|s0151|s0151|s0151|opaque_bytes|pending_responsibility|s0151
yichen.component_user_data/caller-handoff-finalization|IDENTITY|instance|local-raw-files|leaf:yichen.component_user_data/document-container|s0151,s0275,s0276,s0277,s0278,s0280|integer|same_contract_only|component-user-data/{component}/{file}/handoff-finalization/{id}.json|s0151,s0275,s0277,s0278|s0151,s0275,s0276,s0277,s0280|s0151,s0275,s0276,s0277,s0280|integer[s0275]|pending_responsibility|s0151,s0275,s0277
yichen.component_user_data/document-container|IDENTITY|instance|local-raw-files|leaf:yichen.component_user_data/member-projection|s0151,s0153,s0155,s0277,s0278,s0279|integer|same_contract_only|component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin,component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json,component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json|s0151,s0153,s0155,s0278|s0151,s0153,s0155,s0277,s0279|s0151,s0153,s0155,s0277,s0279|integer[s0153,s0154,s0279]|authoritative|s0153,s0155
yichen.component_user_data/local-raw-files|IDENTITY|instance|-||s0151|opaque_bytes|same_contract_only|component-user-data/{component}/{file}|s0151|s0151|s0151|opaque_bytes|opaque_authority|s0151
yichen.component_user_data/member-projection|IDENTITY|member_projection|-||s0151,s0152|opaque_bytes|same_contract_only|component-member-projections-v1/{workspace}/{member_hex}/{component}/user-data/{file},m2/{storage_key}/user-data/{file}|s0151,s0152|s0151,s0152|s0151,s0152|opaque_bytes|opaque_authority|s0151,s0152
yichen.credentials/account-grant-migration|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0186,s0187,s0233,s0234|unversioned_codec|same_contract_only|serveraccount.{binding_sha256}|s0186,s0187|s0186,s0187|s0186,s0187|unversioned_codec|authoritative|s0186,s0187
yichen.credentials/postgres-runtime|OS_PROTECTED|os_user|-||s0185|opaque_bytes|same_contract_only|postgres.runtime|s0185|s0185|s0185|opaque_bytes|authoritative|s0185
yichen.desktop/layout|IDENTITY|person|-||s0137,s0139|integer|same_contract_only|layouts/{file}|s0137,s0139|s0137,s0139|s0137,s0139|integer[s0137,s0138]|authoritative|s0137,s0139
yichen.desktop/lifecycle|SYSTEM|system|-||s0136|integer|same_contract_only|desktop-lifecycle.json|s0136|s0136|s0136|integer[s0136]|authoritative|s0136
yichen.desktop/mode|SYSTEM|system|-||s0135|integer|same_contract_only|runtime-mode.a.json,runtime-mode.b.json|s0135|s0135|s0135|integer[s0135]|authoritative|s0135
yichen.identity/device|IDENTITY|person|-|leaf:yichen.identity/profile,root:OS_PROTECTED|s0016|tuple(license:integer,registration:integer)|same_contract_only|current.ydevice|s0016|s0016|s0016|tuple(license:integer[s0016,s0017],registration:integer[s0016,s0018])|authoritative|s0016
yichen.identity/formal-package|IDENTITY|person|-|root:OS_PROTECTED|s0009|tuple(container:integer,identity:integer,payload:integer)|same_contract_only|formal.yid|s0009|s0009|s0009|tuple(container:integer[s0009,s0010],identity:integer[s0009,s0011],payload:integer[s0009,s0012])|authoritative|s0009
yichen.identity/migration-envelope|USER_ORIGINALS|portable|-|root:OS_PROTECTED|s0023|integer|same_contract_only|{filename}|s0023|s0023|s0023|integer[s0023,s0024]|portable_import|s0023
yichen.identity/profile|IDENTITY|person|-||s0002|integer|same_contract_only|profile.json|s0002|s0002|s0002|integer[s0002,s0013]|authoritative|s0002
yichen.identity/registry|DATA|data_root|-||s0014|integer|same_contract_only|identities/catalog.json|s0014|s0014|s0014|integer[s0014,s0015]|authoritative|s0014
yichen.identity/temporary-import|USER_ORIGINALS|portable|-||s0019|tuple(container:integer,delegation:integer,payload:integer)|same_contract_only|{filename}|s0019|s0019|s0019|tuple(container:integer[s0019,s0020],delegation:integer[s0019,s0021],payload:integer[s0019,s0022])|portable_import|s0019
yichen.interconnect/connections|IDENTITY|person|-|root:OS_PROTECTED|s0037|integer|same_contract_only|interconnect/workspaces-a.json,interconnect/workspaces-b.json|s0037|s0037|s0037|integer[s0037,s0038]|authoritative|s0037
yichen.interconnect/identity-links|IDENTITY|person|-|root:OS_PROTECTED|s0035|integer|same_contract_only|interconnect/personal-links/personal-links-a.json,interconnect/personal-links/personal-links-b.json|s0035|s0035|s0035|integer[s0035,s0036]|authoritative|s0035
yichen.interconnect/network-settings-and-journal|SYSTEM|system|-||s0043|tuple(journal:integer,settings:integer)|same_contract_only|interconnect-network/{file}|s0043|s0043|s0043|tuple(journal:integer[s0043],settings:integer[s0043])|pending_responsibility|s0043
yichen.interconnect/pending-intents|IDENTITY|person|-||s0044|tuple(group:integer,intent:integer)|same_contract_only|personal-conversation-intents/{binding}/pending-a.json,personal-conversation-intents/{binding}/pending-b.json|s0044|s0044|s0044|tuple(group:integer[s0044],intent:integer[s0044])|pending_responsibility|s0044
yichen.interconnect/personal-tls|IDENTITY|person|-|root:OS_PROTECTED|s0039|integer|same_contract_only|interconnect/personal-tls.json|s0039|s0039|s0039|integer[s0039,s0040]|authoritative|s0039
yichen.interconnect/preferences|IDENTITY|person|-|root:OS_PROTECTED|s0041|integer|same_contract_only|interconnect/personal-beichen-a.json,interconnect/personal-beichen-b.json,interconnect/personal-hosting-a.json,interconnect/personal-hosting-b.json,interconnect/personal-name-a.json,interconnect/personal-name-b.json|s0041|s0041|s0041|integer[s0041,s0042]|authoritative|s0041
yichen.interconnect/server-preferences|DATA|data_root|-|root:OS_PROTECTED|s0041|integer|same_contract_only|servers/primary/listener-capacity-a.json,servers/primary/listener-capacity-b.json,servers/primary/listener-preference-a.json,servers/primary/listener-preference-b.json|s0041|s0041|s0041|integer[s0041,s0042]|authoritative|s0041
yichen.interconnect/trust|IDENTITY|person|-|root:OS_PROTECTED|s0033|integer|same_contract_only|interconnect/personal-trust/personal-trust-a.json,interconnect/personal-trust/personal-trust-b.json|s0033|s0033|s0033|integer[s0033,s0034]|authoritative|s0033
yichen.llm_workbench/admission|WORKBENCH|identity_sidecar|-||s0101|tuple(admission:literal,auxiliary:literal)|same_contract_only|b04/admission/{file}|s0101|s0101|s0101|tuple(admission:literal[s0101,s0102],auxiliary:literal[s0101])|pending_responsibility|s0101
yichen.llm_workbench/control-settings|WORKBENCH|identity_sidecar|-||s0108|literal|same_contract_only|v2_control/{file}|s0108|s0108|s0108|literal[s0108]|pending_responsibility|s0108
yichen.llm_workbench/credentials-bootstrap|WORKBENCH|identity_sidecar|-|root:OS_PROTECTED|s0109|tuple(bootstrap:unversioned_codec,secrets:literal)|same_contract_only|v2_control/{file}|s0109|s0109|s0109|tuple(bootstrap:unversioned_codec,secrets:literal[s0109])|pending_responsibility|s0109
yichen.llm_workbench/final-continuation-retained-history|WORKBENCH|identity_sidecar|-||s0100,s0116|literal|same_contract_only|b04/{file}|s0100,s0116|s0100,s0116|s0100,s0116|literal[s0100]|pending_responsibility|s0100,s0116
yichen.llm_workbench/identity-allocation|WORKBENCH|identity_sidecar|-||s0118,s0119|unversioned_codec|same_contract_only|b04/{file}|s0118,s0119|s0118,s0119|s0118,s0119|unversioned_codec|pending_responsibility|s0118,s0119
yichen.llm_workbench/leases|WORKBENCH|identity_sidecar|-||s0103|literal|same_contract_only|b04/leases/{file}|s0103|s0103|s0103|literal[s0103,s0104]|pending_responsibility|s0103
yichen.llm_workbench/ledger-head-checkpoints|WORKBENCH|identity_sidecar|-||s0097,s0113,s0114,s0115|literal|same_contract_only|store/{file}|s0097,s0113,s0114,s0115|s0097,s0113,s0114,s0115|s0097,s0113,s0114,s0115|literal[s0097,s0098]|pending_responsibility|s0097,s0113,s0114,s0115
yichen.llm_workbench/lifecycle|WORKBENCH|identity_sidecar|-||s0105|tuple(auxiliary:literal,lifecycle:literal)|same_contract_only|b04/{file}|s0105|s0105|s0105|tuple(auxiliary:literal[s0105],lifecycle:literal[s0105,s0106])|pending_responsibility|s0105
yichen.llm_workbench/management-catalog|WORKBENCH|identity_sidecar|-||s0111|literal|same_contract_only|v2_control/{file}|s0111|s0111|s0111|literal[s0111,s0112]|pending_responsibility|s0111
yichen.llm_workbench/provider-channels|WORKBENCH|identity_sidecar|-||s0110|tuple(channels:literal,receipt:literal)|same_contract_only|v2_control/{file}|s0110|s0110|s0110|tuple(channels:literal[s0110],receipt:literal[s0110])|pending_responsibility|s0110
yichen.llm_workbench/scheduler|WORKBENCH|identity_sidecar|-||s0117|unversioned_codec|same_contract_only|b04/{file}|s0117|s0117|s0117|unversioned_codec|pending_responsibility|s0117
yichen.llm_workbench/terminal-reports|WORKBENCH|identity_sidecar|-||s0107|tuple(receipt:literal,report:literal)|same_contract_only|b04/{file}|s0107|s0107|s0107|tuple(receipt:literal[s0107],report:literal[s0107])|pending_responsibility|s0107
yichen.llm_workbench/transactions|WORKBENCH|identity_sidecar|-||s0097,s0113|literal|same_contract_only|store/{file}|s0097,s0113|s0097,s0113|s0097,s0113|literal[s0097,s0099]|pending_responsibility|s0097,s0113
yichen.llm_workbench/web-management|WORKBENCH|identity_sidecar|-|leaf:yichen.llm_workbench/credentials-bootstrap|s0254,s0256,s0257|literal|same_contract_only|v2_control/web_management.json|s0254|s0254|s0254|literal[s0255]|authoritative|s0254
yichen.llm_workbench.assets/descriptors|WORKBENCH|identity_sidecar|-||s0122|integer|same_contract_only|assets/{file}|s0122|s0122|s0122|integer[s0122,s0123]|pending_responsibility|s0122
yichen.llm_workbench.assets/host-descriptors|SYSTEM|system|-||s0122|integer|same_contract_only|workbench-assets/{file}|s0122|s0122|s0122|integer[s0122,s0123]|pending_responsibility|s0122
yichen.llmcore/configuration-and-recovery|BEICHEN|identity_sidecar|-|root:OS_PROTECTED|s0120,s0121|literal|same_contract_only|{file}|s0120,s0121|s0120,s0121|s0120,s0121|literal[s0120]|authoritative|s0120,s0121
yichen.localfiles/pending-local-file-refs|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0202|unversioned_codec|same_contract_only|localStorage/yichen.local-files.pending-references.v1|s0202|s0202|s0202|unversioned_codec|pending_responsibility|s0202
yichen.maintenance/auth-refresh|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0312,s0314|integer|same_contract_only|auth-refresh.json|s0312,s0314|s0312,s0314|s0312,s0314|integer[s0312]|pending_responsibility|s0309,s0315
yichen.maintenance/check-cache|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310,s0314,s0330|tuple(record:integer,report:unversioned_codec)|same_contract_only|dependency-check.json,dependency-check.next.json|s0310,s0314,s0330|s0310,s0314,s0330|s0310,s0314|tuple(record:integer[s0310],report:unversioned_codec)|derived_with_authority|s0309,s0315
yichen.maintenance/dependency-state|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310,s0314|tuple(family:integer,snapshot:unversioned_codec)|same_contract_only|deps/cpu.json,deps/cpu.next.json,deps/shared-gpu.json,deps/shared-gpu.next.json|s0310,s0314|s0310,s0314|s0310,s0314|tuple(family:integer[s0310],snapshot:unversioned_codec)|pending_responsibility|s0309,s0315
yichen.maintenance/download-cache|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0311|opaque_bytes|same_contract_only|cache/{hash}/{filename}|s0311|s0311|s0311|opaque_bytes|derived_with_authority|s0309,s0315
yichen.maintenance/download-partials|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0311|opaque_bytes|same_contract_only|cache/{hash}/{filename}.{id}.part|s0311|s0311|s0311|opaque_bytes|pending_responsibility|s0309,s0315
yichen.maintenance/environment-receipts|MANAGED_INSTALLATION|installation|environments|leaf:yichen.maintenance/ownership|s0310,s0314|unversioned_codec|same_contract_only|deps/env/{id}/ready.json|s0310,s0314|s0310,s0314,s0316|s0310,s0314,s0316|unversioned_codec|pending_responsibility|s0309,s0315
yichen.maintenance/environments|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310,s0317,s0325,s0329|opaque_bytes|same_contract_only|deps/env/{id}/{file},deps/py/{id}/{file},deps/work/{id}/{file}|s0310,s0317,s0325,s0329|s0310,s0316,s0317,s0325,s0329|s0310,s0316,s0317|opaque_bytes|opaque_authority|s0309,s0315
yichen.maintenance/github-token|OS_PROTECTED|os_user|-|leaf:yichen.maintenance/ownership|s0312|unversioned_codec|same_contract_only|yichen.update.{binding}.{id}|s0312|s0312|s0312|unversioned_codec|authoritative|s0008,s0309,s0312,s0315
yichen.maintenance/locks|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0309|opaque_bytes|same_contract_only|locks/{file}|s0309|s0309|s0309|opaque_bytes|pending_responsibility|s0309,s0315
yichen.maintenance/ownership|MANAGED_INSTALLATION|installation|-||s0309,s0314|integer|same_contract_only|owner.json|s0309,s0314|s0309,s0314,s0316|s0309,s0314,s0316|integer[s0309]|authoritative|s0309,s0315
yichen.maintenance/probe-scratch|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310|opaque_bytes|same_contract_only|deps/probe/{file}|s0310|s0310|s0309,s0315|opaque_bytes|derived_with_authority|s0309,s0310,s0315
yichen.maintenance/python-index|MANAGED_INSTALLATION|installation|environments|leaf:yichen.maintenance/ownership|s0310,s0314|unversioned_codec|same_contract_only|deps/py/index/{hash}.json,deps/py/index/{hash}.next.json|s0310,s0314|s0310,s0314,s0316|s0310,s0314,s0316|unversioned_codec|pending_responsibility|s0309,s0315
yichen.maintenance/update-prepared|MANAGED_INSTALLATION|installation|update-staging|leaf:yichen.maintenance/ownership|s0313,s0314|integer|same_contract_only|update/u-{id}/prepared.json|s0313,s0314|s0313,s0314|s0313,s0314|integer[s0313]|pending_responsibility|s0309,s0315
yichen.maintenance/update-staging|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0313,s0317,s0325|opaque_bytes|same_contract_only|update/u-{id}/{file}|s0313,s0317,s0325|s0313,s0317,s0325|s0313,s0317,s0325|opaque_bytes|pending_responsibility|s0309,s0315
yichen.models/avatar-library|APP_LOCAL|app_local|-||s0006,s0192|external_format|same_contract_only|{file}|s0006,s0192|s0006,s0192|s0006,s0192|external_format|opaque_authority|s0006,s0192
yichen.models/sovits-deps|BEICHEN|identity_sidecar|sovits-voice||s0318,s0319|integer|same_contract_only|models/gpt-sovits-minimal/.deps-{id}.tmp,models/gpt-sovits-minimal/.deps.json|s0318|s0318|s0318|integer[s0319]|authoritative|s0189,s0318
yichen.models/sovits-voice|BEICHEN|identity_sidecar|-||s0189,s0191|tuple(voice:integer,weights_reference_audio:opaque_bytes)|same_contract_only|models/gpt-sovits-minimal/{file}|s0189,s0191|s0189,s0191|s0189,s0191|tuple(voice:integer[s0189,s0190],weights_reference_audio:opaque_bytes)|opaque_authority|s0189,s0191
yichen.multimedia/playlists-and-resource-refs|IDENTITY|person|-||s0148,s0150|integer|same_contract_only|modules/multimedia/playlists-a.json,modules/multimedia/playlists-b.json|s0148,s0150|s0148,s0150|s0148,s0150|integer[s0148,s0149]|authoritative|s0148,s0150
yichen.notebook/body-codecs|IDENTITY|workspace|document||s0144,s0145|tuple(canvas:integer,elements_assets_extensions_notes:unversioned_codec,page_unit:integer)|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0144,s0145|s0144,s0145|s0144,s0145|tuple(canvas:integer[s0144],elements_assets_extensions_notes:unversioned_codec,page_unit:integer[s0144])|authoritative|s0144,s0145
yichen.notebook/checkpoint|IDENTITY|workspace|sqlite|leaf:yichen.notebook/office-record|s0141,s0143,s0144,s0145,s0215,s0240,s0241|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215,s0240,s0241|s0141,s0143,s0144,s0145,s0215,s0240,s0241|s0141,s0143,s0144,s0145,s0215,s0240,s0241|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
yichen.notebook/document|IDENTITY|workspace|sqlite||s0141,s0143,s0144,s0145,s0215|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215|s0141,s0143,s0144,s0145,s0215|s0141,s0143,s0144,s0145,s0215|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
yichen.notebook/native-portable|USER_ORIGINALS|portable|-||s0144,s0145,s0146|tuple(document_version:integer,format:literal,opaque_extensions:unversioned_codec,version:integer)|same_contract_only|{filename}|s0144,s0145,s0146|s0144,s0145,s0146|s0144,s0145,s0146|tuple(document_version:integer[s0144],format:literal[s0144],opaque_extensions:unversioned_codec,version:integer[s0144])|authoritative|s0144,s0145,s0146
yichen.notebook/office-body-codecs|IDENTITY|workspace|office-record||s0236,s0237,s0238,s0239|tuple(assets:unversioned_codec,deck:tuple(engine_id:literal,engine_version:literal,model:unversioned_codec,snapshot_version:integer),format:literal,format_version:integer,workbook:tuple(engine_id:literal,engine_version:literal,model:unversioned_codec,snapshot_version:integer))|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0236,s0237,s0238,s0239|s0236,s0237,s0238,s0239|s0236,s0237,s0238,s0239|tuple(assets:unversioned_codec,deck:tuple(engine_id:literal[s0236,s0237,s0238],engine_version:literal[s0236,s0237,s0238],model:unversioned_codec,snapshot_version:integer[s0236,s0237,s0238]),format:literal[s0236,s0237,s0238],format_version:integer[s0236,s0237,s0238],workbook:tuple(engine_id:literal[s0236,s0237,s0238],engine_version:literal[s0236,s0237,s0238],model:unversioned_codec,snapshot_version:integer[s0236,s0237,s0238]))|authoritative|s0141
yichen.notebook/office-native-portable|USER_ORIGINALS|portable|-|leaf:yichen.notebook/office-body-codecs|s0237,s0238,s0239|tuple(format:literal,format_version:integer)|same_contract_only|{filename}|s0237,s0238,s0239|s0237,s0238,s0239|s0237,s0238,s0239|tuple(format:literal[s0237,s0238],format_version:integer[s0237,s0238])|authoritative|s0238
yichen.notebook/office-record|IDENTITY|workspace|sqlite||s0141,s0215,s0236,s0240,s0241|integer|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0215,s0236,s0240,s0241|s0141,s0215,s0236,s0240,s0241|s0141,s0215,s0236,s0240,s0241|integer[s0215,s0236,s0240]|authoritative|s0141
yichen.notebook/office-recovery-intent|IDENTITY|workspace|checkpoint|leaf:yichen.notebook/office-record|s0141,s0215,s0240,s0241|integer|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0215,s0240,s0241|s0141,s0215,s0240,s0241|s0141,s0215,s0240,s0241|integer[s0141,s0215,s0241]|authoritative|s0141
yichen.notebook/operation-result|IDENTITY|workspace|sqlite|leaf:yichen.notebook/office-record|s0141,s0143,s0144,s0145,s0215,s0240,s0241|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215,s0240,s0241|s0141,s0143,s0144,s0145,s0215,s0240,s0241|s0141,s0143,s0144,s0145,s0215,s0240,s0241|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
yichen.notebook/source-session|USER_ORIGINALS|portable|-|leaf:yichen.notebook/native-portable,leaf:yichen.notebook/office-native-portable|s0147,s0238,s0240,s0242|external_format|same_contract_only|{filename}|s0147,s0238,s0240,s0242|s0147,s0238,s0240,s0242|s0147,s0238,s0240,s0242|external_format|authoritative|s0147
yichen.notebook/sqlite|IDENTITY|workspace|-||s0141,s0215|integer|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0215|s0141,s0215|s0141,s0215|integer[s0141,s0142]|authoritative|s0141
yichen.notebook/template|IDENTITY|workspace|sqlite||s0141,s0143,s0144,s0145,s0215|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215|s0141,s0143,s0144,s0145,s0215|s0141,s0143,s0144,s0145,s0215|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
yichen.pixel_room/appearance-transfer|WORKSPACE|workspace|-||s0127|integer|same_contract_only|pixel-ai-appearance-cache/appearances.sqlite3|s0127|s0127|s0127|integer[s0127]|pending_responsibility|s0127
yichen.pixel_room/native-room|WORKSPACE|workspace|-||s0124,s0126|integer|same_contract_only|pixel-room/room.sqlite3|s0124,s0126|s0124,s0126|s0124,s0126|integer[s0124,s0125]|pending_responsibility|s0124,s0126
yichen.pixel_room/pixel-assets|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0198|integer|same_contract_only|idb/yichen.pixel-room.assets|s0198|s0198|s0198|integer[s0198]|authoritative|s0198
yichen.pixel_room/pixel-world-fallback|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0197|integer|same_contract_only|localStorage/pixel-room/{id}|s0197|s0197|s0197|integer[s0197]|authoritative|s0197
yichen.planning/planning-view|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0205|unversioned_codec|same_contract_only|localStorage/planning/{id}|s0205|s0205|s0205|unversioned_codec|authoritative|s0205
yichen.profile/avatar-cleanup|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0194|integer|same_contract_only|localStorage/profile-avatar-cleanup/{person}|s0194|s0194|s0194|integer[s0194]|pending_responsibility|s0194
yichen.profile/profile|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0193,s0201|integer|same_contract_only|localStorage/profile/{person}/{file}|s0193,s0201|s0193,s0201|s0193,s0201|integer[s0193]|authoritative|s0193,s0201
yichen.research_reader/correction-reference|IDENTITY|instance|state|leaf:yichen.research_reader/task-baseline,leaf:yichen.research_reader/task-target|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-history-{id}/{file},component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|integer[s0272]|authoritative|s0155,s0270,s0274
yichen.research_reader/correction-source-projection|IDENTITY|instance|task-target|leaf:yichen.research_reader/task-baseline|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-task-{id}/{file}|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273|integer[s0273]|authoritative|s0155,s0267,s0274
yichen.research_reader/prepared-source|IDENTITY|instance|state||s0160,s0162,s0163,s0219|unversioned_codec|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0160,s0162,s0163,s0219|s0160,s0162,s0163,s0219|s0160,s0162,s0163,s0219|unversioned_codec|authoritative|s0155,s0274
yichen.research_reader/question-answer-task-drafts|IDENTITY|instance|state||s0158,s0160,s0162,s0224,s0225,s0272,s0284|unversioned_codec|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0158,s0160,s0162,s0224,s0225,s0272,s0284|s0158,s0160,s0162,s0224,s0225,s0272,s0284|s0158,s0160,s0162,s0224,s0225,s0272,s0284|unversioned_codec|authoritative|s0155,s0274
yichen.research_reader/reading-package|IDENTITY|instance|state||s0160,s0162,s0219,s0220,s0221,s0222,s0223|literal|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0160,s0162,s0219,s0220,s0221,s0222,s0223|s0160,s0162,s0219,s0220,s0221,s0222,s0223|s0160,s0162,s0219,s0220,s0221,s0222,s0223|literal[s0160]|authoritative|s0155,s0274
yichen.research_reader/reading-session|IDENTITY|instance|state||s0161,s0162|literal|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0161,s0162|s0161,s0162|s0161,s0162|literal[s0161]|authoritative|s0155,s0274
yichen.research_reader/saved-reading-session|RESOURCE_DATA|person|-|leaf:yichen.resource_save/ordinary-files|s0158,s0160,s0161,s0162,s0219,s0220,s0221,s0222,s0223,s0237,s0239,s0274,s0299,s0300,s0301,s0302|literal|same_contract_only|{filename}|s0004,s0158,s0237,s0239,s0274,s0299,s0300,s0301,s0302|s0158,s0160,s0161,s0162,s0219,s0220,s0221,s0222,s0223,s0237,s0239,s0274,s0299,s0300,s0301,s0302|s0158,s0160,s0161,s0162,s0219,s0220,s0221,s0222,s0223,s0237,s0239,s0274,s0299,s0300,s0301,s0302|literal[s0158]|authoritative|s0004,s0274
yichen.research_reader/state|IDENTITY|instance|-|leaf:yichen.component_instance/metadata,leaf:yichen.component_user_data/document-container|s0158,s0160,s0161,s0162,s0163,s0219,s0220,s0221,s0222,s0223,s0224,s0225,s0237,s0239,s0265,s0272,s0299,s0300,s0301,s0302|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0158,s0160,s0161,s0162,s0163,s0219,s0220,s0221,s0222,s0223,s0224,s0225,s0237,s0239,s0265,s0272,s0299,s0300,s0301,s0302|s0158,s0160,s0161,s0162,s0163,s0219,s0220,s0221,s0222,s0223,s0224,s0225,s0237,s0239,s0265,s0272,s0299,s0300,s0301,s0302|s0158,s0160,s0161,s0162,s0163,s0219,s0220,s0221,s0222,s0223,s0224,s0225,s0237,s0239,s0265,s0272,s0299,s0300,s0301,s0302|integer[s0158,s0159]|authoritative|s0155,s0274
yichen.research_reader/task-baseline|IDENTITY|instance|-|leaf:yichen.component_user_data/document-container|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-base-{id}/{file}|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267|integer[s0267,s0269]|authoritative|s0155,s0267,s0274
yichen.research_reader/task-history|IDENTITY|instance|-|leaf:yichen.component_user_data/document-container,leaf:yichen.research_reader/task-baseline,leaf:yichen.research_reader/task-target|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-history-{id}/{file}|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0224,s0265,s0267,s0270,s0272,s0273,s0284|integer[s0270,s0271]|authoritative|s0155,s0270,s0274
yichen.research_reader/task-owner|IDENTITY|instance|state|leaf:yichen.component_user_data/caller-handoff-finalization,leaf:yichen.research_reader/task-history,leaf:yichen.research_reader/task-target|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0265,s0285|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-session-v1/{file}|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0265,s0285|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0265,s0285|s0158,s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0265,s0285|integer[s0265,s0266]|authoritative|s0155,s0274
yichen.research_reader/task-target|IDENTITY|instance|-|leaf:yichen.component_user_data/document-container,leaf:yichen.research_reader/task-baseline|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273,s0281,s0282,s0283,s0284,s0285|integer|same_contract_only|component-user-data/yichen.research_reader/instances/i-{instance_digest}/reading-task-{id}/{file}|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273,s0281,s0282,s0283,s0284,s0285|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273,s0281,s0282,s0283,s0284,s0285|s0160,s0162,s0219,s0220,s0221,s0222,s0223,s0267,s0273,s0281,s0282,s0283,s0284,s0285|integer[s0267,s0268]|pending_responsibility|s0155,s0267,s0274
yichen.resource/author-pipeline|SYSTEM|system|-||s0173,s0174|unversioned_codec|same_contract_only|resource-manager/index-pipelines/{id}.pipeline.json||s0173,s0174|s0173,s0174|unversioned_codec|portable_import|s0173,s0174
yichen.resource/baidu-baike-key|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0184|opaque_bytes|same_contract_only|resource.stage2.baidu.baike.{owner_sha256}|s0184|s0184|s0184|opaque_bytes|authoritative|s0184
yichen.resource/index-scheme|SYSTEM|system|-||s0166,s0167,s0168,s0169|integer|same_contract_only|resource-manager/index-schemes/{storage_key}.json|s0166,s0167,s0168,s0169|s0166,s0167,s0168,s0169|s0166,s0167,s0168,s0169|integer[s0166]|authoritative|s0166,s0167,s0168,s0169
yichen.resource/invalid-credential-resolution|USER_ORIGINALS|portable|-||s0164,s0178|unversioned_codec|same_contract_only|{filename}|s0164,s0178|s0164,s0178|s0164,s0178|unversioned_codec|pending_responsibility|s0164,s0178
yichen.resource/managed-imports-and-credentials|SYSTEM|system|-|leaf:yichen.resource/portable-ycr|s0167|opaque_bytes|same_contract_only|resource-manager/credentials/{storage_key}/{file},resource-manager/imports/{storage_key}/{file}|s0167|s0167|s0167|opaque_bytes|opaque_authority|s0167
yichen.resource/ocr-checkpoint|USER_ORIGINALS|portable|-||s0177|integer|same_contract_only|.ocr-work/{id}/journal.json,.ocr-work/{id}/pages/{file}|s0177|s0177|s0177|integer[s0177]|pending_responsibility|s0177
yichen.resource/portable-ycr|USER_ORIGINALS|portable|-||s0007,s0166,s0175,s0176|tuple(credential:integer,index_document:integer,information_package:integer,manifest:integer,user_metadata:integer)|same_contract_only|{filename}|s0007,s0166,s0175,s0176|s0007,s0166,s0175,s0176|s0007,s0166,s0175,s0176|tuple(credential:integer[s0175],index_document:integer[s0166],information_package:integer[s0176],manifest:integer[s0007],user_metadata:integer[s0007])|authoritative|s0007,s0166,s0175,s0176
yichen.resource/resource-review-drafts|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0196,s0203|integer|same_contract_only|localStorage/resource-review/{id}|s0196,s0203|s0196,s0203|s0196,s0203|integer[s0196]|pending_responsibility|s0196,s0203
yichen.resource/stage3-classification-and-jobs|SYSTEM|system|-||s0170,s0171,s0172|unversioned_codec|same_contract_only|resource-manager/stage3-classification-owners/{owner}/design-jobs/{file},resource-manager/stage3-classification-owners/{owner}/stage3-slice-classifications/{id}.stage3-slice.json|s0170,s0171,s0172|s0170,s0171,s0172|s0170,s0171,s0172|unversioned_codec|pending_responsibility|s0170,s0171,s0172
yichen.resource/stage3-materials|SYSTEM|system|-||s0167|opaque_bytes|same_contract_only|resource-manager/stage3/artifacts/{file},resource-manager/stage3/material-input/{file},resource-manager/stage3/ocr-input/{file}|s0167|s0167|s0167|opaque_bytes|pending_responsibility|s0167
yichen.resource/staged-and-review-jsonb|DATA|data_root|-||s0164,s0165,s0218|tuple(fact_review_unit:integer,staged_envelope:integer)|same_contract_only|postgres/{file}|s0164,s0165,s0218|s0164,s0165,s0218|s0164,s0165,s0218|tuple(fact_review_unit:integer[s0165],staged_envelope:integer[s0218])|pending_responsibility|s0164,s0165
yichen.resource.externalcollection/cover-originals|IDENTITY|person|-||s0188|opaque_bytes|same_contract_only|{provider}/{hash}/{filename}|s0188|s0188|s0188|opaque_bytes|opaque_authority|s0188
yichen.resource.externalcollection/credential-bilibili|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0183|unversioned_codec|same_contract_only|external.bilibili.v1.{owner_sha256}|s0179,s0183|s0179,s0183|s0179,s0183|unversioned_codec|authoritative|s0179,s0183
yichen.resource.externalcollection/credential-kugou|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0182|unversioned_codec|same_contract_only|external.kugou.v1.{owner_sha256}|s0179,s0182|s0179,s0182|s0179,s0182|unversioned_codec|authoritative|s0179,s0182
yichen.resource.externalcollection/credential-netease|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0180|unversioned_codec|same_contract_only|external.netease.v1.{owner_sha256}|s0179,s0180|s0179,s0180|s0179,s0180|unversioned_codec|authoritative|s0179,s0180
yichen.resource.externalcollection/credential-qq|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0181|unversioned_codec|same_contract_only|external.qq.v1.{owner_sha256}|s0179,s0181|s0179,s0181|s0179,s0181|unversioned_codec|authoritative|s0179,s0181
yichen.resource_save/ordinary-files|RESOURCE_DATA|person|-||s0004|opaque_bytes|same_contract_only|{filename}|s0004|s0004|s0004|opaque_bytes|opaque_authority|s0004
yichen.runtime/active-release|INSTALLATION|installation|-||s0206,s0327|integer|same_contract_only|active-release.json,active-release.next.json|s0206,s0327|s0206|s0206|integer[s0206]|pending_responsibility|s0206
yichen.runtime/data-root-descriptor|INSTALLATION|installation|-||s0003|integer|same_contract_only|yichen-data-root.json|s0003|s0003|s0003|integer[s0003]|authoritative|s0003
yichen.runtime/installer-backup|INSTALLATION|installation|-||s0321,s0322,s0323,s0324,s0326,s0327|tuple(certificate:integer,inventory:unversioned_codec,journal:integer,owner:integer,payload:opaque_bytes,result:integer)|same_contract_only|.yu/owner.json,.yu/u-{session}/backup-inventory.json,.yu/u-{session}/failed-activation.json,.yu/u-{session}/failed-active-release.json,.yu/u-{session}/failed-next-activation.json,.yu/u-{session}/installer-result.json,.yu/u-{session}/maintenance-journal.interrupted-{id}.json,.yu/u-{session}/maintenance-journal.json,.yu/u-{session}/maintenance-journal.next.json,.yu/u-{session}/maintenance-journal.previous.json,.yu/u-{session}/new-program/{file},.yu/u-{session}/old-data/{file},.yu/u-{session}/old-program/{file},.yu/u-{session}/old-root/active-release.json,.yu/u-{session}/old-root/yichen.exe,.yu/u-{session}/owned-new-program.json,.yu/u-{session}/owned-old-data.json,.yu/u-{session}/owned-old-program.json,.yu/u-{session}/owned-old-root.json,.yu/u-{session}/owner.json|s0321,s0322,s0323,s0324,s0326,s0327|s0321,s0322,s0323,s0324,s0326|s0321,s0322,s0323,s0324,s0326|tuple(certificate:integer[s0323],inventory:unversioned_codec,journal:integer[s0207,s0324],owner:integer[s0323],payload:opaque_bytes,result:integer[s0326])|pending_responsibility|s0323,s0324
yichen.runtime/maintenance-backup-material|MAINTENANCE_BACKUP|portable|-|leaf:yichen.runtime/maintenance-journal|s0321,s0322,s0324|tuple(inventory:unversioned_codec,payload:opaque_bytes)|same_contract_only|yichen-upgrade-{session}/backup-inventory.json,yichen-upgrade-{session}/failed-activation.json,yichen-upgrade-{session}/failed-active-release.json,yichen-upgrade-{session}/failed-data/{file},yichen-upgrade-{session}/failed-next-activation.json,yichen-upgrade-{session}/failed-program/{file},yichen-upgrade-{session}/new-program/{file},yichen-upgrade-{session}/old-data/{file},yichen-upgrade-{session}/old-program/{file},yichen-upgrade-{session}/old-root/active-release.json,yichen-upgrade-{session}/old-root/yichen.exe|s0321,s0322,s0324|s0321,s0322,s0324|s0321,s0322,s0324|tuple(inventory:unversioned_codec,payload:opaque_bytes)|pending_responsibility|s0321,s0322,s0323,s0324
yichen.runtime/maintenance-journal|MAINTENANCE_BACKUP|portable|-||s0208,s0324,s0327|integer|same_contract_only|yichen-upgrade-{session}/maintenance-journal.interrupted-{id}.json,yichen-upgrade-{session}/maintenance-journal.json,yichen-upgrade-{session}/maintenance-journal.next.json,yichen-upgrade-{session}/maintenance-journal.previous.json|s0208,s0324,s0327|s0208,s0324|s0208,s0324|integer[s0207,s0324]|pending_responsibility|s0323,s0324
yichen.runtime/maintenance-pending|SYSTEM|system|-||s0209,s0321,s0327|integer|same_contract_only|maintenance-pending.json,maintenance-pending.next.json|s0209,s0321,s0327|s0209|s0209|integer[s0207]|pending_responsibility|s0209,s0321,s0327
yichen.runtime/postgres-backup|DATA|data_root|-||s0210|integer|same_contract_only|backups/{session}/{file}|s0210|s0210|s0210|integer[s0210]|pending_responsibility|s0210
yichen.runtime/release-manifest|INSTALLATION|installation|-||s0003|integer|same_contract_only|yichen-release-manifest.json|s0003|s0003|s0003|integer[s0003]|authoritative|s0003
yichen.runtime/release-slots|INSTALLATION|installation|-|leaf:yichen.runtime/active-release,leaf:yichen.runtime/release-manifest|s0316,s0320,s0325|opaque_bytes|same_contract_only|.r/{id}/{file},releases/{id}/{file}|s0320,s0321|s0316,s0320,s0325|s0316,s0320,s0325|opaque_bytes|pending_responsibility|s0320
yichen.runtime/root-entrypoints|INSTALLATION|installation|-|leaf:yichen.runtime/active-release,leaf:yichen.runtime/release-slots|s0320,s0322,s0325|opaque_bytes|same_contract_only|check-deps.bat,maintenance.ps1,update-deps.bat,update.bat,yichen.exe|s0322,s0328|s0320,s0322|s0320,s0322|opaque_bytes|derived_with_authority|s0322,s0328
yichen.runtime/root-handoff-staging|INSTALLATION|installation|release-slots|leaf:yichen.runtime/maintenance-pending|s0321,s0322|opaque_bytes|same_contract_only|.r/{id}/.f-active-{id},.r/{id}/.f-next-{id},.r/{id}/.h-{id}/{file},.r/{id}/.h/{file}|s0321,s0322|s0321,s0322|s0321,s0322|opaque_bytes|pending_responsibility|s0321,s0322
yichen.server/license-exchange|DATA|data_root|runtime-descriptor|root:OS_PROTECTED|s0028,s0031|integer|same_contract_only|servers/primary/server-license.ysl,servers/primary/server-license.ysl.next,servers/primary/server-license.ysl.previous|s0028,s0031|s0028,s0031|s0028,s0031|integer[s0031,s0032]|pending_responsibility|s0028,s0031
yichen.server/runtime-descriptor|DATA|data_root|-|root:OS_PROTECTED|s0026,s0028|integer|same_contract_only|servers/primary/server-runtime.json|s0026,s0028|s0026,s0028|s0026,s0028|integer[s0026,s0027]|authoritative|s0026,s0028
yichen.server/sealed-materials|DATA|data_root|runtime-descriptor|root:OS_PROTECTED|s0026,s0030|integer|same_contract_only|servers/primary/server-signing.sealed,servers/primary/tls-private-key.sealed|s0026,s0030|s0026,s0030|s0026,s0030|integer[s0026,s0029]|authoritative|s0026,s0030
yichen.stickers/materials|WORKSPACE|workspace|-||s0070|opaque_bytes|same_contract_only|conversation-stickers/originals/{file},conversation-stickers/small/{file}|s0070|s0070|s0070|opaque_bytes|opaque_authority|s0070
yichen.stickers/sqlite|WORKSPACE|workspace|-|leaf:yichen.stickers/materials|s0070|integer|same_contract_only|conversation-stickers/library.sqlite3|s0070|s0070|s0070|integer[s0070]|authoritative|s0070
yichen.transfer/archived-media|BEICHEN|identity_sidecar|-||s0072|unversioned_codec|same_contract_only|favorites/media-ref-{hash}.json|s0072|s0072|s0072|unversioned_codec|historical_readonly|s0072
yichen.transfer/receive-cache|BEICHEN|identity_sidecar|-||s0072,s0073,s0213,s0259|integer|same_contract_only|conversation-receive-cache/{file}|s0072,s0073,s0213,s0259|s0072,s0073,s0213,s0259|s0072,s0073,s0213,s0259|integer[s0073,s0074]|pending_responsibility|s0073
yichen.transfer/receiver-blob-cache|WORKSPACE|workspace|-||s0073,s0259,s0260,s0261,s0264|tuple(candidate:integer,manifest:integer,marker:integer,payload:opaque_bytes)|same_contract_only|conversation-media-receivers/receiver-cache-markers/{hash}.json,conversation-media-receivers/staging/{hash}/receiver-cache-candidate-v1.json,conversation-media-receivers/{hash}/objects/files/{id}/content,conversation-media-receivers/{hash}/objects/files/{id}/manifest.json,conversation-media-receivers/{hash}/objects/{id}/content,conversation-media-receivers/{hash}/objects/{id}/manifest.json|s0073,s0259,s0260,s0261,s0264|s0073,s0259,s0260,s0261,s0264|s0073,s0259,s0260,s0261,s0264|tuple(candidate:integer[s0074],manifest:integer[s0260],marker:integer[s0074],payload:opaque_bytes)|pending_responsibility|s0260,s0261,s0264
yichen.transfer/submitted-media|BEICHEN|identity_sidecar|-||s0072,s0073,s0214,s0259|integer|same_contract_only|submitted-media/{file}|s0072,s0073,s0214,s0259|s0072,s0073,s0214,s0259|s0072,s0073,s0214,s0259|integer[s0073,s0075,s0235,s0258]|pending_responsibility|s0073
yichen.transfer/user-data-finalization|DATA|data_root|-||s0076,s0077|unversioned_codec|same_contract_only|postgres/{file}|s0076,s0077|s0076,s0077|s0076,s0077|unversioned_codec|pending_responsibility|s0076,s0077
yichen.visual_assets/metadata-and-originals|IDENTITY|person|-||s0129|tuple(metadata:integer,original:opaque_bytes)|same_contract_only|visual-assets/{file}|s0129|s0129|s0129|tuple(metadata:integer[s0129,s0130],original:opaque_bytes)|authoritative|s0129
yichen.visual_preferences/visual-global|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0199|integer|same_contract_only|localStorage/visual-preferences|s0199|s0199|s0199|integer[s0199]|authoritative|s0199
yichen.visual_preferences/visual-instance|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0200|integer|same_contract_only|localStorage/instance-visual-preferences/{id}|s0200|s0200|s0200|integer[s0200]|authoritative|s0200
yichen.voice/wake-cues|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0195|integer|same_contract_only|idb/yichen.automatic-voice.cues.v1|s0195|s0195|s0195|integer[s0195]|authoritative|s0195
yichen.xingshi.formal/backup-jsonl|USER_ORIGINALS|portable|-||s0090|tuple(full:integer,incremental:integer)|same_contract_only|{filename}|s0090|s0090|s0090|tuple(full:integer[s0090],incremental:integer[s0090])|authoritative|s0090
yichen.xingshi.formal/backup-references|DATA|data_root|-||s0089|unversioned_codec|same_contract_only|runtime_state/xingshi-backup-reference.sqlite3|s0089|s0089|s0089|unversioned_codec|pending_responsibility|s0089
yichen.xingshi.formal/host-artifacts|SYSTEM|system|-||s0096|tuple(checkpoint:integer,host_invocation:integer,target_candidate:unversioned_codec)|same_contract_only|xingshi-formal/host-artifacts/{file}|s0096|s0096|s0096|tuple(checkpoint:integer[s0095],host_invocation:integer[s0095],target_candidate:unversioned_codec)|pending_responsibility|s0096
yichen.xingshi.formal/notices|SYSTEM|system|-||s0087|tuple(database:unversioned_codec,payload:integer)|same_contract_only|xingshi-formal/host-artifacts/notices/terminal-notices.sqlite3|s0087|s0087|s0087|tuple(database:unversioned_codec,payload:integer[s0087])|pending_responsibility|s0087
yichen.xingshi.formal/repair-proposals|DATA|data_root|-||s0088|unversioned_codec|same_contract_only|runtime_state/xingshi-repair-proposals.sqlite3|s0088|s0088|s0088|unversioned_codec|pending_responsibility|s0088"""
_CATALOG_REQUIRED_ROOTS = """APP_LOCAL|external_preserve|app-local/ai-avatar/models|s0006
BEICHEN|whole_data|sidecars/beichen/{person}|s0001
DATA|whole_data|resolved-data-root|s0001
IDENTITY|whole_data|identities/{person}|s0002
INSTALLATION|maintenance_control|stable-installation-root|s0003
MAINTENANCE_BACKUP|external_preserve|user-selected-maintenance-backup-root|s0207
MANAGED_INSTALLATION|external_preserve|canonical-installation-parent/yc-{hash}|s0309,s0315
OS_PROTECTED|os_protected_store|same-os-user/yichen.protected.secret.v1|s0008
OWNER_INJECTED|external_preserve|original-owner-injected-path|s0226
RESOURCE_DATA|external_preserve|resource-data/{person}/{component}/{hash}/{filename}|s0004
SYSTEM|whole_data|system|s0001
USER_ORIGINALS|external_preserve|user-selected-originals|s0007
WEBVIEW|external_preserve|actual-webview-origin-profile|s0005
WORKBENCH|whole_data|sidecars/llm-workbench/{person}|s0001
WORKSPACE|whole_data|workspaces/{workspace}|s0002"""
_CATALOG_REQUIRED_SOURCES = """s0001|crates/yichen-runtime/src/data_root.rs|rust:items:enum.DataDirectory,impl.DataDirectory,impl.DataRootLayout,struct.DataRootLayout
s0002|crates/yichen-identity/src/profile.rs|rust:items:fn.read_profile,fn.validate_wire,fn.write_new_profile,impl.IdentityProfilePaths,struct.IdentityLocalProfileWire
s0003|crates/yichen-runtime/src/upgrade.rs|rust:items:struct.DataRootDescriptor,struct.ReleaseManifest
s0004|apps/yichen-desktop/src-tauri/src/resource_save.rs|rust:items:fn.save
s0005|apps/yichen-desktop/src-tauri/tauri.conf.json|json:tauri-config-without-release-version
s0006|apps/yichen-desktop/src-tauri/src/ai_avatar_model_library.rs|rust:items:fn.managed_library_root,fn.validate_codex_v2_runtime_contract,fn.validate_desktop_pet_package,fn.validate_live2d_package,fn.validate_relative_reference,fn.validate_vrm_package
s0007|crates/yichen-resource/src/manager.rs|rust:items:fn.decode_legacy_manager_user_metadata_extension,fn.decode_manager_user_metadata_extension,fn.write_manager_user_metadata_extension,struct.LegacyResourceManagerItemUserMetadata,struct.LegacyResourceManagerUserMetadataExtension,struct.ResourceManagerUserMetadataExtension
s0008|crates/yichen-platform-credentials/src/protected_secret_store.rs|rust:items:const.SERVICE_NAME
s0009|crates/yichen-identity/src/package.rs|rust:items:fn.associated_data,fn.create_package_bytes,fn.parse_package,fn.unlock_bytes,fn.validate_extensions,fn.validate_header,struct.FormalIdentityHeaderWire,struct.PrivatePayload
s0010|crates/yichen-identity/src/package.rs|rust:const:CONTAINER_VERSION
s0011|crates/yichen-identity/src/package.rs|rust:const:IDENTITY_VERSION
s0012|crates/yichen-identity/src/package.rs|rust:const:PAYLOAD_VERSION
s0013|crates/yichen-identity/src/profile.rs|rust:const:PROFILE_SCHEMA_VERSION
s0014|crates/yichen-identity/src/local_registry.rs|rust:items:impl.LocalIdentityRecord,impl.LocalIdentityRegistry,struct.LocalIdentityRecordWire,struct.LocalIdentityRegistryWire
s0015|crates/yichen-identity/src/local_registry.rs|rust:const:REGISTRY_VERSION
s0016|crates/yichen-identity/src/device.rs|rust:items:enum.DeviceType,fn.read_registration,fn.validate_extensions,impl.DeviceLicenseClaims,struct.DeviceLicenseClaimsWire,struct.DeviceLicenseWire,struct.DeviceRegistrationWire
s0017|crates/yichen-identity/src/device.rs|rust:const:LICENSE_VERSION
s0018|crates/yichen-identity/src/device.rs|rust:const:REGISTRATION_VERSION
s0019|crates/yichen-identity/src/temporary.rs|rust:items:fn.associated_data,fn.parse_package,fn.validate_claims,fn.validate_validity,impl.TemporaryDelegationClaims,struct.TemporaryDelegationClaimsWire,struct.TemporaryIdentityHeaderWire,struct.TemporaryPrivatePayload
s0020|crates/yichen-identity/src/temporary.rs|rust:const:CONTAINER_VERSION
s0021|crates/yichen-identity/src/temporary.rs|rust:const:DELEGATION_VERSION
s0022|crates/yichen-identity/src/temporary.rs|rust:const:PAYLOAD_VERSION
s0023|crates/yichen-identity/src/migration.rs|rust:items:fn.begin_export,fn.open_import,impl.StreamContext,struct.HeaderWire
s0024|crates/yichen-identity/src/migration.rs|rust:const:SCHEMA_VERSION
s0025|crates/yichen-identity/src/governance_credential.rs|rust:items:fn.build_stored_credential,fn.credential_secret_reference,fn.load_or_create_receipt_signing_key,fn.require_password_matches,struct.StoredCredentialWire
s0026|crates/yichen-identity/src/server_runtime.rs|rust:items:fn.create,fn.descriptor_from_wire,fn.from_bytes,fn.material_aad,fn.read_descriptor,fn.to_bytes,fn.validate_revocation_marker,struct.ServerRuntimeCredentialWire,struct.ServerRuntimeSealedMaterialWire
s0027|crates/yichen-identity/src/server_runtime.rs|rust:const:DESCRIPTOR_VERSION
s0028|crates/yichen-server/src/initialization.rs|rust:items:const.SERVER_LICENSE_FILE,const.SERVER_RUNTIME_DESCRIPTOR_FILE,const.SERVER_SIGNING_MATERIAL_FILE,const.TLS_PRIVATE_MATERIAL_FILE,fn.create_license,fn.verify_license
s0029|crates/yichen-identity/src/server_runtime.rs|rust:const:SEALED_MATERIAL_VERSION
s0030|apps/yichen-desktop/src-tauri/src/server_runtime_material.rs|rust:items:fn.load_explicit_repair_candidate_with,fn.load_from_license_path,fn.read_sealed
s0031|crates/yichen-contracts/src/server_license.rs|rust:items:impl.ServerLicenseClaims,struct.ServerLicense,struct.ServerLicenseClaims
s0032|crates/yichen-contracts/src/server_license.rs|rust:const:SERVER_LICENSE_SCHEMA_VERSION
s0033|apps/yichen-desktop/src-tauri/src/personal_device_trust_store.rs|rust:items:fn.persist_slot,fn.read_slot,fn.verify_state,struct.PersistedTrustSlot,struct.PersonalDeviceTrustState,struct.PersonalHandshakeSequence
s0034|apps/yichen-desktop/src-tauri/src/personal_device_trust_store.rs|rust:const:STORE_SCHEMA_VERSION
s0035|apps/yichen-desktop/src-tauri/src/personal_identity_link_store.rs|rust:items:enum.PersonalLinkInvitationStatus,fn.normalize_state,fn.persist_slot,fn.read_slot,fn.validate_link_record,fn.validate_state,struct.PersistedPersonalLinkSlot,struct.PersonalIdentityLinkRecord,struct.PersonalIdentityLinkState,struct.PersonalLinkInvitationRecord
s0036|apps/yichen-desktop/src-tauri/src/personal_identity_link_store.rs|rust:const:STORE_SCHEMA_VERSION
s0037|apps/yichen-desktop/src-tauri/src/workspace_connections.rs|rust:items:fn.normalize_connections,fn.read_slot,fn.save_store_unlocked,fn.validate_connections,struct.KnownWorkspaceConnection,struct.WorkspaceConnectionStoreWire
s0038|apps/yichen-desktop/src-tauri/src/workspace_connections.rs|rust:const:STORE_SCHEMA_VERSION
s0039|apps/yichen-desktop/src-tauri/src/personal_tls_material.rs|rust:items:fn.metadata_path,fn.publish_new_metadata,fn.stage_new_metadata,fn.store_new_material,impl.PersonalTlsMaterialStore,struct.PersonalTlsMetadata
s0040|apps/yichen-desktop/src-tauri/src/personal_tls_material.rs|rust:const:SCHEMA_VERSION
s0041|apps/yichen-desktop/src-tauri/src/interconnect_preferences.rs|rust:items:fn.load_slots,fn.name_slots,fn.personal_directory,fn.read_slot,fn.save_slots,fn.server_capacity_slots,struct.ListenerPreference,struct.ServerCapacityPreference,struct.WorkspaceNamePreference
s0042|apps/yichen-desktop/src-tauri/src/interconnect_preferences.rs|rust:const:SCHEMA_VERSION
s0043|apps/yichen-desktop/src-tauri/src/interconnect_network.rs|rust:items:fn.read_slot,fn.read_update_journal,struct.DurableNetworkUpdateJournal,struct.PersistedNetworkSettings
s0044|apps/yichen-desktop/src-tauri/src/personal_conversation_commands/pending_intents.rs|rust:items:enum.GroupOperation,fn.read,fn.save,fn.validate_content,fn.validate_file,fn.validate_group,struct.PendingContentIntent,struct.PendingFileIntent,struct.PendingGroupIntent,struct.PendingIntent,struct.Wire
s0045|core/beichen_hub/state_store/schema.py|python:module
s0046|core/beichen_hub/state_store/schema.py|python:assignment:RUNTIME_STATE_SCHEMA_VERSION
s0047|core/beichen_hub/state_store/database.py|python:module
s0048|core/beichen_hub/experience_journal/schema.py|python:module
s0049|core/beichen_hub/experience_journal/schema.py|python:assignment:EXPERIENCE_JOURNAL_SCHEMA_VERSION
s0050|core/beichen_hub/experience_journal/database.py|python:module
s0051|core/beichen_hub/experience_journal/service.py|python:items:definition._SHUTDOWN_MANIFEST_VERSION,method.ExperienceJournalService._shutdown_manifest_matches,method.ExperienceJournalService._write_shutdown_manifest
s0052|core/beichen_hub/xingshi_graph/notebook_v3.py|python:items:class.ActiveNoteField,class.LedgerDestroyReceipt,class.LedgerReadyReceipt,class.NotebookIncrementalBackupService,class.NotebookIncrementalRestoreService,class.ThreadLedgerRef,class.ThreadLedgerTask,definition.NOTEBOOK_V3_MIGRATIONS,definition.NOTEBOOK_V3_SCHEMA,function._canonical_json,function._decode_active_note,function._decode_destroy_receipt,function._decode_task,function._validate_notebook_backup_change,function._validated_task_values
s0053|core/beichen_hub/xingshi_graph/notebook_v3.py|python:assignment:NOTEBOOK_V3_SCHEMA_VERSION
s0054|core/beichen_hub/contracts/common.py|python:items:class.ContractModel,definition.SCHEMA_VERSION
s0055|core/beichen_hub/prompting/persona_store.py|python:items:function._encode_persona_state,function._persona_static_payload,method.JsonPersonaStateStore._read,method.JsonPersonaStateStore._write,method.JsonPersonaStateStore._write_governed
s0056|core/beichen_hub/personality_model.py|python:items:class.CapacityProbeRecord,class.PersonalityModelBinding,class.PersonalityModelState,method.PersonalityModelControlService._read_from_disk,method.PersonalityModelControlService._write_atomically
s0057|core/beichen_hub/personality_model.py|python:assignment:PERSONALITY_MODEL_SCHEMA_VERSION
s0058|core/beichen_hub/application.py|python:items:method.RuntimeHubSettingsStore._module01_runtime_from_payload,method.RuntimeHubSettingsStore._read_from_disk,method.RuntimeHubSettingsStore._write
s0059|core/beichen_hub/application.py|python:items:method.BeichenApplication._load_automation_settings,method.BeichenApplication._validated_automation_settings,method.BeichenApplication._write_automation_settings
s0060|core/beichen_hub/native_frontend.py|python:items:class.NativeFrontendSettingsStore
s0061|core/beichen_hub/model_roles.py|python:items:method.ModelRoleSettings._normalize,method.ModelRoleSettings._read,method.ModelRoleSettings._validate_binding,method.ModelRoleSettings._write
s0062|core/beichen_hub/connectors/framework.py|python:items:class.FrameworkSettings,method.FrameworkSettingsStore.load,method.FrameworkSettingsStore.update
s0063|core/beichen_hub/connectors/napcat.py|python:items:class.NapCatAgentOutputConfig,class.NapCatContentSafetyConfig,class.NapCatForwardConfig,class.NapCatMediaConfig,class.NapCatOutboundTarget,class.NapCatQQSettings,class.NapCatRateLimitConfig,class.NapCatReplyConfig,class.NapCatReverseWebSocketConfig,class.NapCatSegmentationConfig,class.NapCatSpeechConfig,class.NapCatWhitelistConfig,class.NapCatWorkModeOverride,method.NapCatSettingsStore._write,method.NapCatSettingsStore.load
s0064|core/beichen_hub/tools/vision_control/settings.py|python:items:class.VisionControlSettings,method.VisionControlSettingsStore._from_mapping,method.VisionControlSettingsStore.load,method.VisionControlSettingsStore.save
s0065|core/beichen_hub/sequence_protocol/management.py|python:items:method.ProtocolCompositionAuthor._candidate,method.ProtocolCompositionAuthor._connect
s0066|core/beichen_hub/sequence_protocol/author_lifecycle.py|python:module
s0067|core/beichen_hub/sequence_protocol/invocation_journal.py|python:items:class.ProtocolInvocationPin,function._checkpoint_value,function._json,method.SQLiteProtocolInvocationJournal._connect,method.SQLiteProtocolInvocationJournal._ensure_columns
s0068|core/beichen_hub/sequence_protocol/package_manifest.py|python:module
s0069|core/beichen_hub/capabilities/tool_package_storage.py|python:module
s0070|apps/yichen-desktop/src-tauri/src/conversation_sticker_library.rs|rust:items:fn.normalize_tags,fn.open,fn.parse_stored,fn.stored_row,fn.validate_original,fn.validate_small,struct.StickerSnapshot,struct.StoredImage,struct.StoredItem
s0071|core/beichen_hub/memes/service.py|python:items:definition._ITEM_COLUMNS_SQL,definition._SCHEMA,method.MemeLibraryService.__init__,method.MemeLibraryService._attachment,method.MemeLibraryService._category_tags,method.MemeLibraryService._finish_snapshot,method.MemeLibraryService._initialize,method.MemeLibraryService._item,method.MemeLibraryService._persist_snapshot_request,method.MemeLibraryService._restore_item,method.MemeLibraryService._restore_term,method.MemeLibraryService._tag_ids,method.MemeLibraryService._taxonomy,method.MemeLibraryService._trash_item,method.MemeLibraryService._upgrade_empty_catalog,method.MemeLibraryService.export_archive,method.MemeLibraryService.freeze_profile,method.MemeLibraryService.import_bytes,method.MemeLibraryService.mutate,method.MemeLibraryService.outgoing_path,method.MemeLibraryService.owns_snapshot_retention,method.MemeLibraryService.prepare_attachment,method.MemeLibraryService.query,method.MemeLibraryService.read_outgoing,method.MemeLibraryService.select,method.MemeLibraryService.snapshot
s0072|crates/yichen-transfer/src/conversation.rs|rust:items:fn.persist_media_reference,fn.read_archived_media,struct.ArchivedMedia
s0073|crates/yichen-transfer/src/host.rs|rust:items:const.CONVERSATION_RECEIVE_CACHE_SCHEMA_VERSION,const.CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION
s0074|crates/yichen-transfer/src/host.rs|rust:const:CONVERSATION_RECEIVE_CACHE_SCHEMA_VERSION
s0075|crates/yichen-transfer/src/host.rs|rust:const:CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION
s0076|crates/yichen-transfer/src/task_store/userdata_finalization.rs|rust:items:enum.ComponentUserDataFinalizationPhase,fn.decode,fn.write_fact,struct.ComponentUserDataFinalization,struct.ComponentUserDataFinalizationIntent
s0077|crates/yichen-transfer/src/storage.rs|rust:items:fn.transfer_migration_set
s0078|core/beichen_hub/conversation_history.py|python:items:function._decode_history_message,function._decode_history_session,function._strict_json_object,function._valid_history_attachment,function._valid_history_block,function._valid_history_progress,method.ConversationHistoryStore.__init__,method.ConversationHistoryStore._migrate_system_message_role,method.ConversationHistoryStore._record_message
s0079|apps/yichen-desktop/src-tauri/src/beichen_conversation_queue.rs|rust:items:fn.load_ledger,fn.persist_ledger,fn.reconcile_record_values,struct.DurableConversationLedger,struct.DurableConversationRecord,struct.QuarantinedConversationRecord
s0080|apps/yichen-desktop/src-tauri/src/beichen_conversation_inbox.rs|rust:items:fn.load_ledger,fn.load_repair_evidence_ledger,fn.persist_ledger,fn.persist_repair_evidence_ledger,struct.ConversationTerminalDelivery,struct.ConversationTerminalLedger,struct.QuarantinedTerminalRecord,struct.RepairConversationEvidence,struct.RepairEvidenceLedger
s0081|apps/yichen-desktop/src-tauri/src/beichen_workbench_delivery.rs|rust:items:fn.open,fn.required,struct.DeliveryBinding,struct.PreparedSubmission,struct.PreparedTaskInput
s0082|core/beichen_hub/recovery/cognition_cache.py|python:items:definition.COGNITION_RECOVERY_CACHE_CONTRACT,function._entry_payload,method.CognitionRecoveryCache.__init__,method.CognitionRecoveryCache._migrate_entry_scope_columns
s0083|core/beichen_hub/xingshi_boundary_pending.py|python:items:method.TaskBoundaryPendingRepository.__init__,method.TaskBoundaryPendingRepository._completion_evidence,method.TaskBoundaryPendingRepository._completion_hash,method.TaskBoundaryPendingRepository._envelope_hash
s0084|apps/yichen-desktop/src-tauri/src/beichen_recovery.rs|rust:items:fn.read_recovery_attempt_file,fn.receipt_sha256,struct.BeichenIncidentSummary,struct.BeichenRecoveryAttemptReceipt,struct.GenerationMarker,struct.GenerationReceipt,struct.RepairEffectsGrantReceipt,struct.RepairShellMarker,struct.RollbackIntent
s0085|apps/yichen-desktop/src-tauri/src/xingshi_recovery.rs|rust:items:fn.load_prepared_fence,fn.load_recovery_health,fn.persist_recovery_health,fn.validate_prepared_fence,struct.CompletedOfflineFence,struct.FailedOfflineFence,struct.PersistedRecoveryHealth,struct.PreparedOfflineFence
s0086|core/beichen_hub/recovery/repair_channel.py|python:items:method.RepairChannelService._incident_context,method.RepairChannelService._read_guidance_receipt,method.RepairChannelService._save_channel,method.RepairChannelService._write_json_atomically
s0087|apps/yichen-desktop/src-tauri/src/xingshi_notice.rs|rust:items:fn.encoded,struct.PendingNotice,struct.XingshiNotice
s0088|apps/yichen-desktop/src-tauri/src/xingshi_repair.rs|rust:items:fn.load,fn.validate_frozen_candidate,fn.with_store,struct.MemoryAttemptSnapshot,struct.Proposal
s0089|apps/yichen-desktop/src-tauri/src/xingshi_backup_reader.rs|rust:items:struct.ArtifactJournal,struct.ReferenceEvidence,struct.ReferenceMaterial
s0090|crates/yichen-xingshi-runtime/src/backup.rs|rust:items:enum.BackupJsonlEntry,struct.BackupJsonlEnvelope,struct.XingshiBackupManifest,struct.XingshiBackupTableManifest,struct.XingshiIncrementalBackupChange,struct.XingshiIncrementalBackupManifest
s0091|core/beichen_hub/xingshi_graph/formal_artifact_lifecycle.py|python:items:class.FormalArtifactPublication,definition._PUBLICATION_FILES_SCHEMA,definition._SCHEMA,function._json
s0092|core/beichen_hub/xingshi_graph/formal_result_store.py|python:items:class.FormalResultStore,function._bytes
s0093|core/beichen_hub/xingshi_graph/formal_material_index.py|python:module
s0094|core/beichen_hub/xingshi_graph/formal_material_index.py|python:assignment:INDEX_VERSION
s0095|apps/yichen-desktop/src-tauri/src/xingshi_formal.rs|rust:items:fn.decode_checkpoint,fn.load_checkpoint,fn.load_host_invocation,fn.save_checkpoint,fn.save_host_invocation,struct.FormalFrozenTargetArtifact,struct.FormalModelStepCheckpoint,struct.FormalModelStepTicket,struct.FormalRunCheckpoint,struct.FormalTargetSnapshotCheckpoint,struct.StoredFormalHostInvocation,struct.StoredFormalRunCheckpoint
s0096|apps/yichen-desktop/src-tauri/src/xingshi_formal.rs|rust:impl:FormalHostArtifactStore
s0097|core/yichen_llm_workbench/v2/store/records.py|python:module
s0098|core/yichen_llm_workbench/v2/store/records.py|python:assignment:STORE_SCHEMA_VERSION
s0099|core/yichen_llm_workbench/v2/store/records.py|python:literal-field:LedgerTransaction.schema_version
s0100|core/yichen_llm_workbench/v2/store/final_records.py|python:items:class.FinalLedgerCandidate,class.PostFinalChildClosureRecord,class.PostFinalChildResultRecord,method.FinalLedgerStore._read_auxiliary_cleanup_manifest,method.FinalLedgerStore._read_auxiliary_cleanup_receipts,method.FinalLedgerStore._read_retained_history_manifest,method.FinalLedgerStore.load_final_candidate,method.FinalLedgerStore.load_record
s0101|core/yichen_llm_workbench/v2/admission.py|python:items:class.AdmissionIntent,class.AdmissionTaskSettingsSnapshot,class.RetiredAdmissionMarker
s0102|core/yichen_llm_workbench/v2/admission.py|python:assignment:ADMISSION_SCHEMA_VERSION
s0103|core/yichen_llm_workbench/v2/leases.py|python:items:class.LeaseFence,class.ObservedWallClockHighWater,class._ObservedClockState
s0104|core/yichen_llm_workbench/v2/leases.py|python:assignment:LEASE_SCHEMA_VERSION
s0105|core/yichen_llm_workbench/v2/lifecycle.py|python:items:class.BarrierDomainEvidence,class.ConsultationObligationEvidence,class.ConsultationTimeoutResolution,class.ControllerTerminalClosure,class.EffectLeaseFence,class.EffectStartAuthorizationFact,class.EffectStartCommitFact,class.EffectStartReceipt,class.FinalizationGuardEvidence,class.LifecycleCommandReceipt,function._payload_dict,function._read_json_model,function._read_json_object
s0106|core/yichen_llm_workbench/v2/lifecycle.py|python:assignment:LIFECYCLE_SCHEMA_VERSION
s0107|core/yichen_llm_workbench/v2/terminal_reports.py|python:items:class.TerminalReport,class.TerminalReportArtifact,class.TerminalReportDeliveryReceipt,class.TerminalReportError,method.TerminalReportStore._read_receipt_locked,method.TerminalReportStore._receipt_body
s0108|core/yichen_llm_workbench/v2/control_settings.py|python:items:class.ControlSettingsAuthorityDocument,class.DurableSettingsApplyReceipt,class.SettingChange,method.WorkbenchV2SettingsStore._load_authority,method.WorkbenchV2SettingsStore._write_authority
s0109|core/yichen_llm_workbench/v2/credential_store.py|python:items:class.SecretEntry,class.SecretsDocument,class._LegacyCatalogBootstrapDocument,method.CredentialStore._load,method.CredentialStore._load_bootstrap_document,method.CredentialStore._write,method.CredentialStore._write_bootstrap_document
s0110|core/yichen_llm_workbench/v2/provider_management.py|python:items:class.ProviderCatalogApplyReceipt,function._canonical_channel_row,function._catalog_sha256,function._state_from_payload
s0111|core/yichen_llm_workbench/v2/management_catalog.py|python:items:class.ManagedCatalogApplyReceipt,class.ManagedMCPEntry,class.ManagedMCPToolDeclaration,class.ManagedSkillEntry,class.ManagedToolPackageEntry,class._ManagedCatalogAuthorityDocument,method.ManagedCatalogAuthority._load_document,method.ManagedCatalogAuthority._write_document
s0112|core/yichen_llm_workbench/v2/management_catalog.py|python:assignment:MANAGED_CATALOG_SCHEMA_VERSION
s0113|core/yichen_llm_workbench/v2/store/store.py|python:items:function._startup_receipt_json,method.ImmutableJsonLedger._parse_transaction,method.ImmutableJsonLedger._validate_transaction_payload,method.ImmutableJsonLedger._write_head,method.TaskExecutionStore._seal_for_record,method.TaskExecutionStore._validate_finalization_seal,method.TaskExecutionStore.load_checkpoint,method.TaskExecutionStore.save_checkpoint,method._B03SealedSecretPort._decode,method._StartupAuthorityGate._read_journal,method._StartupAuthorityGate._read_state,method._StartupAuthorityGate._validate_record
s0114|core/yichen_llm_workbench/v2/store/events.py|python:module
s0115|core/yichen_llm_workbench/v2/store/projections.py|python:items:class.InboxItem,class.InboxProjection,class.LifecycleCommandFact,class.ProjectedTimelineEntry,class.TaskProjection,function.projection_event_value
s0116|core/yichen_llm_workbench/v2/store/auxiliary_cleanup.py|python:module
s0117|core/yichen_llm_workbench/v2/scheduler.py|python:items:class.SchedulerState,class.SchedulerTaskRecord,method.DurableMainScheduler._load_locked,method.DurableMainScheduler._save_locked
s0118|core/yichen_llm_workbench/v2/store/identity_allocator.py|python:items:class.IdentityAllocatorProjection,class.IdentityReservation,class.NameLeaseReleaseFact,class.StartupNameOccupancyRetirementFact,class.UnpublishedChildIdentityCompensationFact,function._plain_payload,function._wire_validate
s0119|core/yichen_llm_workbench/v2/identity_contracts.py|python:module
s0120|core/llm_core/runtime.py|python:items:method.LLMCoreRuntime._write_recovery_snapshot
s0121|core/llm_core/config_store.py|python:items:method.ConfigStore._read_json,method.ConfigStore._write_model,method.ConfigStore._write_raw_json
s0122|apps/yichen-desktop/src-tauri/src/workbench_assets.rs|rust:items:fn.validate_canonical_component_input_metadata,struct.InputAssetRecord,struct.JobInputPins,struct.JobReconciliation,struct.PublishedArtifactRecord
s0123|apps/yichen-desktop/src-tauri/src/workbench_assets.rs|rust:const:ASSET_CONTRACT_VERSION
s0124|apps/yichen-desktop/src-tauri/src/personal_pixel_sources.rs|rust:items:fn.read_position,fn.read_projection,fn.write_position,struct.Position,struct.SourceKey
s0125|apps/yichen-desktop/src-tauri/src/personal_pixel_sources.rs|rust:const:PERSONAL_PIXEL_ROOM_SCHEMA_VERSION
s0126|apps/yichen-desktop/src-tauri/src/personal_pixel_room.rs|rust:items:fn.decode,fn.load_world,fn.open_store,fn.persist_world
s0127|apps/yichen-desktop/src-tauri/src/pixel_ai_appearance_cache.rs|rust:items:fn.decode,fn.load_manifest,fn.store_manifest_parts,struct.AppearanceManifest,struct.ManifestPart
s0128|apps/yichen-desktop/src-tauri/src/annotation_store.rs|rust:items:fn.hex_identifier,fn.load,fn.read_snapshot_file,fn.save,fn.save_with_tombstone_compaction,fn.snapshot_path,fn.validate_anchor,fn.validate_id,fn.validate_scope,fn.validate_snapshot,fn.validate_stored_record,struct.AnnotationRecord,struct.AnnotationSnapshot,struct.StoredMutation
s0129|apps/yichen-desktop/src-tauri/src/visual_assets.rs|rust:items:fn.read_metadata,fn.validate_stored_metadata,struct.StoredVisualAsset
s0130|apps/yichen-desktop/src-tauri/src/visual_assets.rs|rust:const:STORE_VERSION
s0131|apps/yichen-desktop/src-tauri/src/browser_service/settings.rs|rust:items:enum.BrowserSitePolicy,fn.read_settings,fn.write_settings,struct.BrowserSitePolicySnapshot
s0132|apps/yichen-desktop/src-tauri/src/browser_service/recipes.rs|rust:items:enum.ManagedRecipeAction,enum.ManagedRecipeParameterKind,enum.ManagedRecipeStep,enum.ManagedRecipeTermination,struct.ManagedRecipeDescriptor,struct.ManagedRecipeLimits,struct.ManagedRecipeParameter
s0133|apps/yichen-desktop/src-tauri/src/browser_service/operation_store.rs|rust:items:fn.encode_bounded,fn.read_running,fn.read_terminal,fn.validate_identity,struct.RunningRecord,struct.TerminalRecord
s0134|apps/yichen-desktop/src-tauri/src/browser_service/artifacts.rs|rust:items:fn.descriptor_digest,fn.validate_artifact_reference,struct.StoredArtifactReceipt,struct.StoredReceiptRecord
s0135|crates/yichen-runtime/src/mode.rs|rust:items:enum.RuntimeMode,struct.RuntimeModeWire
s0136|apps/yichen-desktop/src-tauri/src/lifecycle.rs|rust:items:fn.load_close_behavior,fn.persist_close_behavior,struct.PersistedPreferences
s0137|crates/yichen-contracts/src/desktop_layout.rs|rust:items:enum.DesktopLayoutWindowPresentation,struct.DesktopLayoutDesktop,struct.DesktopLayoutSnapshot,struct.DesktopLayoutWindow
s0138|crates/yichen-contracts/src/desktop_layout.rs|rust:const:DESKTOP_LAYOUT_CONTRACT_VERSION
s0139|apps/yichen-desktop/src-tauri/src/layout.rs|rust:items:fn.deserialize_snapshot,fn.load_snapshot,fn.migrate_legacy_snapshot,fn.write_snapshot,struct.LegacyDesktopLayoutSnapshot
s0140|core/beichen_hub/xingshi_graph/design_store.py|python:items:definition.WORKSPACE_LAYOUT_VERSION,function._normalize_node_payload,function._normalize_table_payload,method.XingshiDesignWorkspace._load,method.XingshiDesignWorkspace._write_locked
s0141|crates/yichen-notebook/src/lib.rs|rust:items:const.STORE_VERSION,fn.bounded_json,fn.checkpoint_clear_guarded,fn.checkpoint_guarded,fn.checkpoints,fn.commit_fingerprint,fn.commit_guarded,fn.decode_recovery_intent,fn.existing_store_version,fn.fingerprint,fn.get,fn.initialize_or_migrate_store,fn.list,fn.load_checkpoint,fn.next_revision,fn.office_commit_fingerprint,fn.open,fn.operation,fn.parse,fn.record_operation,fn.replay,fn.template_commit_guarded,fn.template_delete_guarded,fn.templates,fn.validate_checkpoint,fn.validate_document,fn.validate_existing_document,fn.validate_existing_owner_before_write,fn.validate_key,fn.validate_operation_document,fn.validate_operation_result,fn.validate_recovery_intent,fn.validate_revision,fn.validate_stored_payloads
s0142|crates/yichen-notebook/src/lib.rs|rust:const:STORE_VERSION
s0143|apps/yichen-desktop-ui/src/modules/notebook/repository.ts|typescript:items:CheckpointInput,NotebookRepository,SaveOptions,legacyDocument
s0144|apps/yichen-desktop-ui/src/tools/document-core/contracts.ts|typescript:items:CanvasData,CanvasNode,DocumentNote,ElementData,FlowData,Json,LeafAnchor,LeafDocument,LeafReferenceLocation,NativeSnapshot,NotebookAsset,NotebookDocument,PageSpec,PageTemplate,PageUnit
s0145|apps/yichen-desktop-ui/src/tools/document-core/document-model.ts|typescript:items:assertDimension,assertFlow,assertHyperlink,assertImageUrl,assertJsonTree,assertLeafAnchor,assertPage,assertPassiveControl,assertSafeSvg,assertSize,checkedTableRows,date,decodeNative,decodeNativeSnapshot,encodeNative,encodeNativeSnapshot,fail,identifier,object,own,parseSnapshot,revision,snapshotLimits,text,validateDocument,validateNativeSnapshot,validateTemplate,visitElements
s0146|apps/yichen-desktop-ui/src/tools/document-core/native-codec.ts|typescript:module
s0147|apps/yichen-desktop-ui/src/modules/notebook/instance-service.ts|typescript:items:NotebookInstanceBinding,NotebookSourceOpenInput,NotebookSourceOpenOutcome,OpenCommon,SourceEntry,closeNotebookSource,enabledCapabilities,exportNotebookBytes,inputReferences,openNotebookSource,releaseSourceReferences,scopeKey,scopeVersion,showSource
s0148|apps/yichen-desktop/src-tauri/src/multimedia_store.rs|rust:items:enum.PlaylistAvailability,enum.PlaylistResourceRef,fn.read_slots,fn.validate_playlists,struct.Playlist,struct.PlaylistEntry,struct.PlaylistSnapshot,struct.StoredSnapshot
s0149|apps/yichen-desktop/src-tauri/src/multimedia_store.rs|rust:const:SCHEMA_VERSION
s0150|apps/yichen-desktop-ui/src/modules/multimedia/adapters/desktop-playlists.ts|typescript:module
s0151|apps/yichen-desktop/src-tauri/src/component_user_data.rs|rust:items:fn.append_segments,fn.atomic_replace_in_root,fn.atomic_replace_in_root_with_commit,fn.atomic_replace_in_root_with_publish,fn.delete_from_root,fn.ensure_component_root,fn.ensure_plain_directory,fn.ensure_relative_directories,fn.ensure_tree_has_no_links,fn.existing_component_root,fn.existing_relative_target,fn.list_from_root,fn.plain_directory_exists,fn.publish_component_user_data_file,fn.read_from_root,fn.relative_segments,fn.valid_path_segment,fn.validate_component_id,fn.validate_person_id
s0152|apps/yichen-desktop/src-tauri/src/component_member_data_scope.rs|rust:items:enum.MemberStorageLayout,fn.checked_directory,fn.checked_subdirectories,fn.component_namespace,fn.hex_identifier,fn.lower_hex,fn.unsafe_directory_metadata,fn.verified_root,impl.MemberComponentDataScope,struct.MemberComponentDataScope
s0153|apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts|typescript:module
s0154|apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts|typescript:literal:USER_DATA_DOCUMENT_FORMAT_VERSION
s0155|apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.ts|typescript:items:ComponentUserDataTool,DocumentStoreEntry,authorizedTools,componentUserDataDocumentRelativePath,createComponentUserDataDocumentStore,documentStores,requireStandardComponentUserDataTool,resolveComponentUserDataDocumentOperation,withComponentUserDataDocumentOperation
s0156|apps/yichen-desktop/src-tauri/src/component_instance_persistence.rs|rust:items:fn.migrate_legacy,fn.read_candidate,fn.validate_records,fn.validate_snapshot,struct.ComponentMetadataSnapshot,struct.LegacyComponentMetadataSnapshot
s0157|apps/yichen-desktop/src-tauri/src/component_instance_persistence.rs|rust:const:METADATA_SCHEMA_VERSION
s0158|components/system/yichen.research_reader/frontend/controller.ts|typescript:items:parseReaderState,parseReadingFile,record,serializeReaderState,serializeReadingFile
s0159|components/system/yichen.research_reader/frontend/controller.ts|typescript:literal:RESEARCH_READER_STATE_VERSION
s0160|components/system/yichen.research_reader/frontend/domain/schema.ts|typescript:module
s0161|components/system/yichen.research_reader/frontend/domain/player.ts|typescript:items:readSettings,restoreReadingSession
s0162|components/system/yichen.research_reader/frontend/domain/types.ts|typescript:module
s0163|components/system/yichen.research_reader/frontend/source-reader.ts|typescript:module
s0164|crates/yichen-resource/src/storage.rs|rust:items:fn.resource_migration_set
s0165|crates/yichen-contracts/src/resource_index_stage.rs|rust:items:struct.ResourceIndexBoundaryReviewEntry,struct.ResourceIndexFactReviewUnit,struct.ResourceIndexFactSnapshot,struct.ResourceIndexStageState
s0166|crates/yichen-contracts/src/resource_manager.rs|rust:items:struct.ResourceIndexScheme
s0167|apps/yichen-desktop/src-tauri/src/resource_manager.rs|rust:items:fn.import_root,fn.load_index_scheme,fn.persist_managed_import_source,fn.save_index_scheme,fn.stage3_material_input_root,fn.stage3_ocr_allowed_input_root,fn.write_stage3_managed_artifacts
s0168|crates/yichen-contracts/src/resource_index_prompt.rs|rust:module
s0169|crates/yichen-contracts/src/resource_stage1_prompt.rs|rust:module
s0170|apps/yichen-desktop/src-tauri/src/resource_stage3_classification_runtime.rs|rust:items:fn.parse_classification_definition,struct.Stage3ClassificationModelOutput
s0171|crates/yichen-resource/src/stage3/classification.rs|rust:items:struct.Stage3ClassificationRegistry
s0172|crates/yichen-contracts/src/resource_stage3_slice.rs|rust:module
s0173|crates/yichen-resource/src/pipeline_registry.rs|rust:items:fn.load_resource_index_pipeline_registry
s0174|crates/yichen-contracts/src/resource_index_pipeline.rs|rust:module
s0175|crates/yichen-contracts/src/resource_credential.rs|rust:module
s0176|crates/yichen-contracts/src/resource_information_package.rs|rust:module
s0177|apps/yichen-desktop/src-tauri/src/resource_stage3_ocr_checkpoint.rs|rust:items:fn.read_journal,fn.validate_journal_binding,fn.validate_journal_shape,fn.write_journal,struct.CheckpointArtifact,struct.CheckpointExecutionTrace,struct.CheckpointJournal,struct.CheckpointPage,struct.OcrCheckpointIdentity
s0178|crates/yichen-resource/src/invalid_credential_resolution.rs|rust:items:fn.build_invalid_credential_resolution_intent,fn.inspect_invalid_credential_resolution_file,fn.invalid_credential_resolution_intent_sha256
s0179|apps/yichen-desktop/src-tauri/src/external_platform.rs|rust:items:fn.load_credential,fn.owner_scoped_credential_reference,fn.save_credential_unlocked
s0180|apps/yichen-desktop/src-tauri/src/external_platform/netease.rs|rust:items:fn.from_json,fn.netease_commit_login_credential,fn.netease_load_credential,fn.to_json,struct.NeteaseCredential
s0181|apps/yichen-desktop/src-tauri/src/external_platform/qq.rs|rust:items:fn.from_json,fn.qq_commit_login_credential,fn.qq_load_credential,fn.qq_save_credential,fn.to_json,struct.QqCredential
s0182|apps/yichen-desktop/src-tauri/src/external_platform/kugou.rs|rust:items:fn.kugou_commit_login_credential,fn.kugou_load_credential,fn.kugou_restore_device,impl.KugouCredential,impl.KugouDevice,struct.KugouCredential,struct.KugouDevice
s0183|apps/yichen-desktop/src-tauri/src/external_platform/bilibili.rs|rust:items:fn.bilibili_commit_login_credential,fn.bilibili_load_credential,fn.bilibili_save_credential,fn.from_json,fn.to_json,struct.BilibiliCredential
s0184|apps/yichen-desktop/src-tauri/src/baidu_baike_credentials.rs|rust:items:fn.api_key_is_valid,fn.credential_reference_for_owner,fn.load_api_key_with_store,fn.save_api_key_with_store
s0185|apps/yichen-desktop/src-tauri/src/postgres.rs|rust:fn:load_or_create_credential
s0186|apps/yichen-desktop/src-tauri/src/server_account_credentials.rs|rust:items:fn.credential_reference,fn.load_reference,fn.replace_reference,fn.with_secret_store,impl.ServerAccountCredentialStore,struct.AccountGrantStoreAdapter,struct.ServerAccountCredentialStore
s0187|crates/yichen-interconnect/src/client/credentials.rs|rust:items:fn.credential_reference,fn.load_account_authentication,fn.persist_account_grant,struct.AccountCredentialBinding
s0188|apps/yichen-desktop/src-tauri/src/external_cover_cache.rs|rust:items:fn.parse_cover_ref,fn.persist_bytes,fn.provider_store,fn.read_cover_path
s0189|core/llm_core/local_deploy/sovits_contract.py|python:module
s0190|core/llm_core/local_deploy/sovits_contract.py|python:assignment:VOICE_SCHEMA_VERSION
s0191|core/beichen_hub/sovits_importer.py|python:items:function._package_contract
s0192|apps/yichen-desktop/src-tauri/src/ai_avatar_model_library.rs|rust:fn:managed_library_root
s0193|apps/yichen-desktop-ui/src/components/profile/profile-model.ts|typescript:items:LocalProfile,PersonProfile,ProfileContactMethod,ProfileLink,ProfilePrivacy,ProfileStatus,boundedText,hasDisallowedControlCharacter,normalizeAvatarAssetId,normalizeContactMethods,normalizeIanaTimezone,normalizeLinks,normalizeMergedInterestVisibility,normalizeMergedInterests,normalizePrivacy,normalizeProfile,normalizeStatus,normalizeStringList,normalizeWebUrl,optionalBoolean,requiredBoolean
s0194|apps/yichen-desktop-ui/src/components/profile/profile-avatar-cleanup.ts|typescript:items:CleanupEnvelope,CleanupSnapshot,ProfileAvatarCleanupEntry,cleanupChecksum,cleanupEntryKey,normalizeCleanupEntries,normalizeCleanupEntry,parseCleanupEnvelope,profileAvatarCleanupStorageKeys
s0195|apps/yichen-desktop-ui/src/speech/wake-cues.ts|typescript:items:cueDatabase,importWakeCue
s0196|apps/yichen-desktop-ui/src/components/resources/resource-review-controller.tsx|typescript:items:ResourceReviewDraftRecovery,readResourceReviewDraftRecovery,resourceReviewDraftRecoveryKey,writeResourceReviewDraftRecovery
s0197|apps/yichen-desktop-ui/src/modules/pixel-room/world-storage.ts|typescript:items:WorldEnvelope,assertOwner,assertOwnerMatches,encodeWorldEnvelope,readWorldEnvelope,storageRecord,worldStorageKey
s0198|apps/yichen-desktop-ui/src/modules/pixel-room/room-assets.ts|typescript:items:PixelRoomAssetMetadata,StoredAssetData,StoredAssetMetadata,openAssetDatabase,publicMetadata,storedData,storedMetadata,validateAssetDescriptor,validateAssetReference,validatePersonId
s0199|apps/yichen-desktop-ui/src/design/visual-preferences.ts|typescript:items:VisualBackgroundAppearance,VisualPreferences,VisualSlideshow,VisualSolidAppearance,normalizeAssetId,normalizeAssetIds,normalizeGlobalVisualSurfaces,normalizeHexColor,normalizeInteger,normalizeOpacity,normalizeVisualPreferences,normalizeVisualSolidAppearance,normalizeVisualSurfaceAppearance
s0200|apps/yichen-desktop-ui/src/design/instance-visual-preferences.ts|typescript:items:BrowserVisualPreferences,InstanceVisualPreferences,InstanceVisualSlot,normalizeBrowserVisualPreferences,normalizeInstanceVisualPreferences,readStored,storageKey,validateBrowserOwner,validatePersonAndOwner,validateRichOwner,writeStored
s0201|apps/yichen-desktop-ui/src/components/profile/profile-store.ts|typescript:items:ProfileEnvelope,ProfileSnapshot,parseProfileEnvelope,profileChecksum,profileStorageKeys
s0202|apps/yichen-desktop-ui/src/modules/local-files/local-files-pending-reference.ts|typescript:items:LocalFileOperationReference,LocalFilesPendingReferences,STORAGE_KEY,valid
s0203|apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx|typescript:items:ResourceStage1DirectReviewDraft,ResourceStage1StructureReviewDraft,Stage1ReviewDraftRecovery,readStage1ReviewRecovery,resourceStage1DirectDraftFromRecovery,stage1ReviewRecoveryKey,writeStage1ReviewRecovery
s0204|apps/yichen-desktop-ui/src/modules/ai-avatar/settings.ts|typescript:items:aiAvatarSettingsStorageKey,loadAiAvatarSettings,migrateLegacyBubbles,migrateLegacyLive2dSettings,normalizeAiAvatarSettings,normalizeAiAvatarSettingsUnchecked,normalizeBubbles,normalizeDesktopPetSettings,normalizeLive2dSettings,normalizeModeSettings,normalizeVrm3dSettings,saveAiAvatarSettings
s0205|apps/yichen-desktop-ui/src/modules/planning/view-preferences.ts|typescript:module
s0206|apps/yichen-maintenance/src/activation.rs|rust:items:fn.decode_descriptor,fn.read_active_record,fn.validate_descriptor,fn.write_active_release,struct.ActiveRelease
s0207|apps/yichen-maintenance/src/transaction.rs|rust:items:struct.MaintenanceJournal,struct.PendingUpdate
s0208|apps/yichen-maintenance/src/transaction.rs|rust:struct:MaintenanceJournal
s0209|apps/yichen-maintenance/src/transaction.rs|rust:struct:PendingUpdate
s0210|crates/yichen-postgres-runtime/src/backup.rs|rust:items:enum.BackupDatabaseKind,enum.BackupKind,struct.BackupManifest
s0211|core/beichen_hub/xingshi_graph/schema.py|python:module
s0212|core/beichen_hub/runtime_evidence.py|python:items:method.RuntimeEvidenceService.__init__
s0213|crates/yichen-transfer/src/conversation_received_cache.rs|rust:items:fn.cache_name,fn.complete_received_media_publication,fn.purge_received_cache,fn.release_received_media_run,fn.restore_received_cache,fn.write_cache_record,struct.CachedReceivedMedia
s0214|crates/yichen-transfer/src/conversation_submitted_media.rs|rust:items:enum.ConversationSubmittedMediaKind,enum.SubmittedBlob,fn.complete_selected_publication,fn.freeze_selected_publication,fn.generated_chart_identity,fn.hold_generated_chart_publication,fn.hold_meme_snapshot_publication,fn.is_held,fn.materialize_generated_chart,fn.materialize_meme_snapshot,fn.purge_submitted_media,fn.records,fn.release_submitted_media_run,fn.restore_submitted_media,fn.snapshot_identity,fn.validate_generated_chart_media,fn.validate_generated_chart_record,fn.validate_generated_chart_request,fn.validate_generated_chart_source,fn.validate_snapshot_record,fn.write_record,struct.ConversationGeneratedChartProducerV1,struct.ConversationGeneratedChartRefV1,struct.ConversationGeneratedChartRequestV1,struct.ConversationGeneratedChartResultV1,struct.ConversationGeneratedChartSourceV1,struct.ConversationMemeSnapshotProducerV2,struct.ConversationMemeSnapshotRefV2,struct.ConversationMemeSnapshotRequestV2,struct.ConversationMemeSnapshotResultV2,struct.ConversationSubmittedMediaRunHold,struct.SubmittedMedia
s0215|crates/yichen-contracts/src/notebook.rs|rust:items:enum.NotebookOfficeKind,struct.NotebookCheckpoint,struct.NotebookCheckpointPutRequest,struct.NotebookCommitReceipt,struct.NotebookCommitResult,struct.NotebookOfficeRecord,struct.NotebookRecoveryIntent,struct.NotebookTemplateRecord
s0216|crates/yichen-components/src/instance.rs|rust:items:struct.ComponentInstancePersistenceRecord
s0217|crates/yichen-contracts/src/component.rs|rust:items:enum.ComponentInstanceState,struct.ComponentInstanceRecord
s0218|crates/yichen-resource/src/staged_execution_envelope.rs|rust:items:enum.ResourceStagedExecutionPhase,enum.ResourceStagedFactUnitPlanSelection,fn.decode_resource_staged_execution_envelope,fn.encode_resource_staged_execution_envelope,struct.ResourceStagedBoundaryHandoff,struct.ResourceStagedBoundaryPreparedWork,struct.ResourceStagedExecutionBinding,struct.ResourceStagedExecutionCredentialBinding,struct.ResourceStagedExecutionEnvelope,struct.ResourceStagedExecutionRootBinding,struct.ResourceStagedFactUnitPlan,struct.ResourceStagedFactUnitPlanEntry,struct.ResourceStagedLastAppliedWork
s0219|components/system/yichen.research_reader/frontend/domain/validation.ts|typescript:module
s0220|components/system/yichen.research_reader/frontend/domain/mode-validation.ts|typescript:module
s0221|components/system/yichen.research_reader/frontend/domain/graph-validation.ts|typescript:module
s0222|components/system/yichen.research_reader/frontend/domain/records.ts|typescript:module
s0223|components/system/yichen.research_reader/frontend/domain/json.ts|typescript:module
s0224|components/system/yichen.research_reader/frontend/question-state.ts|typescript:module
s0225|components/system/yichen.research_reader/frontend/task-draft.ts|typescript:module
s0226|core/beichen_hub/tools/vision_control/settings.py|python:items:definition.DEFAULT_STATE_PATH,definition.MODULE_DIR
s0227|core/beichen_hub/experience_journal/contracts.py|python:module
s0228|core/beichen_hub/experience_journal/normalization.py|python:module
s0229|core/beichen_hub/capabilities/tool_package_author.py|python:items:method.ToolPackageAuthor._connect,method.ToolPackageAuthor._head,method.ToolPackageAuthor._read,method.ToolPackageAuthor._save_operation
s0230|core/beichen_hub/capabilities/tool_package_contracts.py|python:items:class.ToolBinding,class.ToolBindingDependency,class.ToolPackageDefinition,class.ToolPackageManifest,function.validate_object_schema
s0231|core/beichen_hub/contracts/sequence_protocol.py|python:module
s0232|core/beichen_hub/sequence_protocol/interfaces.py|python:items:class.ProtocolInterfaceFileStore
s0233|crates/yichen-contracts/src/server_account.rs|rust:items:fn.validate_account_hex,fn.validate_server_account_name,impl.ServerAccountGrant,struct.ServerAccountGrant
s0234|crates/yichen-contracts/src/remote_wire.rs|rust:items:struct.RemoteRegistrationSecret
s0235|crates/yichen-transfer/src/conversation_submitted_media.rs|rust:const:CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V2
s0236|crates/yichen-notebook/src/office_document.rs|rust:items:fn.bounded_string,fn.budget,fn.feature,fn.finite,fn.identifier,fn.index,fn.integer,fn.is_office_record,fn.object,fn.validate_asset,fn.validate_deck,fn.validate_engine,fn.validate_formula,fn.validate_json_tree,fn.validate_native_document,fn.validate_office_record,fn.validate_workbook,fn.version
s0237|apps/yichen-desktop-ui/src/tools/office/contracts/models.ts|typescript:items:DeckElement,DeckElementBase,DeckImageElement,DeckModelV1,DeckPage,DeckShapeElement,DeckTextElement,NativeDeckDocument,NativeDocumentBase,NativeOfficeDocument,NativeWorkbookDocument,OFFICE_BUDGETS,OFFICE_FORMAT,OFFICE_FORMAT_VERSION,OfficeDocumentByKind,OfficeDocumentKind,OfficeRasterAsset,UNIVER_VERSION
s0238|apps/yichen-desktop-ui/src/tools/office/host/native-codec.ts|typescript:items:OfficeNativeErrorCode,OfficeNativeFormatError,OfficeNativeReadResult,allowedWorkbookResources,boundedString,cloneNativeOfficeDocument,encodeNativeOfficeDocument,fail,finite,identifier,integer,readNativeOfficeBytes,record,unsafeFormula,validateAsset,validateDeck,validateJsonTree,validateNativeOfficeDocument,validateWorkbook
s0239|apps/yichen-desktop-ui/src/tools/office/host/raster-assets.ts|typescript:items:OfficeRasterDimensions,inspectOfficeRasterAsset,inspectOfficeRasterBytes
s0240|apps/yichen-desktop-ui/src/modules/notebook/office-record.ts|typescript:items:OfficeRecord,OfficeSummary,isOfficeKind,officeRecordForWrite,officeRevision,officeSummary,orderedJson,readOfficeRecord,sameOfficeDocument
s0241|apps/yichen-desktop-ui/src/modules/notebook/office-repository.ts|typescript:items:NotebookOfficeRepository,NotebookOfficeRepositoryPort,OfficeOwnerBinding,ScopedInvoker,objectKind,validInteger
s0242|apps/yichen-desktop-ui/src/modules/notebook/office-source.ts|typescript:items:NotebookOfficeSource,NotebookOfficeSourceFormat,PendingSource,PreparedSource
s0243|apps/yichen-desktop/src-tauri/src/annotation_store_local_object.rs|rust:items:fn.local_object_delete,fn.local_object_list,fn.local_object_load_locked,fn.local_object_save_locked,fn.local_object_upsert,fn.read_local_snapshot,fn.unsafe_path_metadata,fn.validate_local_snapshot,fn.validate_snapshot_files,impl.LocalAnnotationScope,struct.LocalAnnotationScope,struct.LocalAnnotationSnapshot
s0244|apps/yichen-desktop/src-tauri/src/annotation_store_records.rs|rust:items:fn.atomic_write_snapshot,fn.delete,fn.next_revision,fn.remember_entries,fn.replay,fn.trim_oldest_mutations_to_store_budget,fn.upsert,fn.validate_collections
s0245|crates/yichen-contracts/src/component_member_projection.rs|rust:items:enum.NativeMemberComponentProjectionObject,fn.lower_hex,impl.NativeMemberComponentProjectionObject
s0246|apps/yichen-desktop/src-tauri/src/annotation_store.rs|rust:const:STORE_VERSION
s0247|core/beichen_hub/application.py|python:items:method.BeichenApplication.__init__
s0248|core/beichen_hub/search_channels.py|python:items:class._SearchSettings,method.BeichenSearchChannels.__init__,method.BeichenSearchChannels._read,method.BeichenSearchChannels._snapshot,method.BeichenSearchChannels._write,method.BeichenSearchChannels.apply
s0249|core/beichen_hub/search_channels.py|python:literal-field:_SearchSettings.schema_version
s0250|core/beichen_hub/capabilities/engineering/documents.py|python:class:EngineeringDocumentService
s0251|core/beichen_hub/capabilities/engineering/filesystem.py|python:items:class.EngineeringFileService,function._file_write_lock
s0252|core/beichen_hub/capabilities/engineering/scope.py|python:items:class.EngineeringScopeResolver,class.ResolvedEngineeringPath
s0253|core/beichen_hub/capabilities/engineering/provider.py|python:items:method.EngineeringCapabilityProvider.__init__
s0254|core/yichen_llm_workbench/v2/web_management.py|python:items:class.FrozenWebManagementSnapshot,class.WebCredentialState,class.WebManagementAuthority,class.WebManagementAvailability,class.WebPolicySettings,function._credential_facts,function._policy_from_sanitized_search,function._snapshot_payload
s0255|core/yichen_llm_workbench/v2/web_management.py|python:assignment:WEB_MANAGEMENT_SCHEMA_VERSION
s0256|core/yichen_llm_workbench/contracts.py|python:items:class.WebSearchBackend,class.WebSearchSafeSearch,class.WebSearchSettingsConfig,class.WebSearchTimeRange,definition.RETIRED_WEB_SEARCH_BACKENDS,definition.WEB_SEARCH_RETIREMENT_NOTICE
s0257|core/yichen_llm_workbench/v2/credential_store.py|python:items:class.CredentialScope,function._preflight_search,function._retire_search_projection,function._scrub_search,function._stable_ref,function._synchronize_search_projection,function.native_search_credential_ref,method.CredentialStore.__init__,method.CredentialStore._sync_owned_catalog_projections,method.CredentialStore.bootstrap_legacy_catalogs,method.CredentialStore.clear_native_search_secret,method.CredentialStore.describe_native_search,method.CredentialStore.set_native_search_secret
s0258|crates/yichen-transfer/src/conversation_submitted_media.rs|rust:const:CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3
s0259|crates/yichen-transfer/src/conversation.rs|rust:items:definition.DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS,fn.default,fn.new_with_cache_retention,struct.ConversationAttachmentCacheRetention
s0260|crates/yichen-transfer/src/conversation_media.rs|rust:items:fn.new,fn.new_with_receiver_cache_retention,fn.object_directory,fn.stage_directory,fn.validate_retirement_receipt,struct.ConversationMediaSnapshotStore,struct.UploadManifest
s0261|crates/yichen-transfer/src/conversation_media_cache.rs|rust:items:fn.cache_marker_path,fn.cache_pin,fn.check_receiver_cache_budget,fn.has_pending_receiver_blob,fn.prepare_receiver_cache_candidate,fn.purge_completed_receiver_cache,struct.CacheMarker,struct.Candidate
s0262|core/beichen_hub/data_chart_toolkit/source_registry.py|python:items:class.ChartSourceRegistry,function._fingerprint,function._identity,function._json_object,function._read,function.inspect_png,function.owned_path
s0263|core/beichen_hub/data_chart_toolkit/service.py|python:items:method.DataChartService.__init__,method.DataChartService._attach_images,method.DataChartService._materialize_image,method.DataChartService.execute,method.DataChartService.maintain_sources,method.DataChartService.outgoing_path,method.DataChartService.owns_source_retention
s0264|apps/yichen-desktop/src-tauri/src/conversation_media_download_client.rs|rust:fn:receive
s0265|components/system/yichen.research_reader/frontend/task-owner-state.ts|typescript:module
s0266|components/system/yichen.research_reader/frontend/task-owner-state.ts|typescript:literal:READER_TASK_OWNER_VERSION
s0267|components/system/yichen.research_reader/frontend/task-documents.ts|typescript:module
s0268|components/system/yichen.research_reader/frontend/task-documents.ts|typescript:literal:READER_TASK_DOCUMENT_VERSION
s0269|components/system/yichen.research_reader/frontend/task-documents.ts|typescript:literal:READER_TASK_BASELINE_VERSION
s0270|components/system/yichen.research_reader/frontend/task-history.ts|typescript:module
s0271|components/system/yichen.research_reader/frontend/task-history.ts|typescript:literal:READER_TASK_HISTORY_VERSION
s0272|components/system/yichen.research_reader/frontend/question-correction-reference.ts|typescript:module
s0273|components/system/yichen.research_reader/frontend/domain/question-correction-wire.ts|typescript:module
s0274|components/system/yichen.research_reader/frontend/host-ports.ts|typescript:items:ReaderDocumentHost,SavedReadingPackage,createReaderHostPorts,saveReadingPackage
s0275|apps/yichen-desktop/src-tauri/src/private_tool_runtime/owner_finalization.rs|rust:module
s0276|apps/yichen-desktop/src-tauri/src/private_tool_runtime/owner.rs|rust:items:fn.digest,fn.raw_sha256,fn.reference,fn.validate_document_proposal,struct.OwnerConsumptionReceipt,struct.PersistentConsumptionBinding
s0277|apps/yichen-desktop/src-tauri/src/component_user_data_loan.rs|rust:module
s0278|crates/yichen-webview-native/src/lib.rs|rust:items:fn.durable_move,fn.wide_null
s0279|apps/yichen-desktop/src-tauri/src/component_user_data_gc.rs|rust:module
s0280|crates/yichen-contracts/src/pdi_relay.rs|rust:fn:pdi_relay_canonical_sha256
s0281|components/system/yichen.research_reader/frontend/domain/task-target.ts|typescript:module
s0282|components/system/yichen.research_reader/frontend/domain/question-target.ts|typescript:module
s0283|components/system/yichen.research_reader/frontend/domain/forms.ts|typescript:module
s0284|components/system/yichen.research_reader/frontend/domain/questions.ts|typescript:module
s0285|components/system/yichen.research_reader/frontend/domain/workbench.ts|typescript:module
s0286|apps/yichen-desktop/src-tauri/src/component_local_runtime.rs|rust:fn:install
s0287|apps/yichen-desktop/src-tauri/src/component_local_profile_cache.rs|rust:module
s0288|apps/yichen-desktop/src-tauri/src/component_local_profile_cache.rs|rust:const:REGISTRATION_FORMAT
s0289|apps/yichen-desktop/src-tauri/src/component_local_profile_cache.rs|rust:const:RELEASE_FORMAT
s0290|apps/yichen-desktop/src-tauri/src/component_local_realm.rs|rust:items:fn.component_local_surface_open,fn.new,fn.prepare_profile_operation,fn.retire_record,struct.RealmHost
s0291|apps/yichen-desktop/src-tauri/src/component_local_realm_windows.rs|rust:items:enum.RegistrationState,enum.RetirementAction,fn.abandon_profiles,fn.create,fn.enqueue_retired,fn.reap_profiles,fn.refresh_retired,fn.retire,fn.retirement_action,impl.CreatedProfile,impl.RegistrationState,impl.RetiredProfile,struct.CreatedProfile,struct.ProfileUpkeep,struct.RealmOwner,struct.RetiredProfile
s0292|crates/yichen-webview-native/src/windows_native/browser_environment_exit.rs|rust:module
s0293|crates/yichen-component-realm/src/windows.rs|rust:items:fn.create,fn.create_profile,fn.observe_browser_exit
s0294|apps/yichen-desktop/src-tauri/src/governance_credential_retirement.rs|rust:module
s0295|apps/yichen-desktop/src-tauri/src/governance_credential_retirement.rs|rust:const:PENDING_CREDENTIAL_SCHEMA_VERSION
s0296|apps/yichen-desktop/src-tauri/src/auth.rs|rust:fn:authenticated_governance_retirement_scope
s0297|apps/yichen-desktop/src-tauri/src/governance_credentials.rs|rust:fn:load_host
s0298|crates/yichen-xingshi-runtime/src/governance.rs|rust:items:enum.GovernanceCredentialState,fn.credential_retirement_snapshot,fn.lock_governance_revision,fn.lock_governance_state,fn.positive_u64,fn.row_to_external_core,fn.row_to_external_core_without_governance,fn.try_client,struct.ExternalCoreAdminRecord
s0299|components/system/yichen.research_reader/frontend/delivered-images.ts|typescript:module
s0300|apps/yichen-desktop-ui/src/components/component-standard-tools/task-image.ts|typescript:declaration:inspectComponentTaskPng
s0301|apps/yichen-desktop-ui/src/tools/standard-tools/task-image-contract.ts|typescript:declaration:MAX_COMPONENT_TASK_IMAGE_BYTES
s0302|components/system/yichen.research_reader/frontend/limits.ts|typescript:declaration:MAX_PACKAGE_BYTES
s0303|core/beichen_hub/memes/service.py|python:assignment:MEME_LIBRARY_SCHEMA_VERSION
s0304|core/beichen_hub/multimedia_toolkit/cache.py|python:items:class.MaterialCache,function.caller_scope
s0305|core/beichen_hub/multimedia_toolkit/service.py|python:items:class.MultimediaService,class._DeadlineContext
s0306|core/beichen_hub/multimedia_toolkit/provider.py|python:items:method.MultimediaCapabilityProvider.__init__
s0307|core/beichen_hub/multimedia_toolkit/sources.py|python:items:class.MediaSources,function._public_headers,function.download_public,function.validate_public_url
s0308|core/beichen_hub/multimedia_toolkit/subtitles.py|python:items:function.parse_subtitles,function.seconds
s0309|apps/yichen-maintenance/src/managed.rs|rust:items:impl.Lease,impl.ManagedContext,struct.ManagedContext,struct.Ownership
s0310|apps/yichen-maintenance/src/managed/deps.rs|rust:module
s0311|apps/yichen-maintenance/src/managed/download.rs|rust:module
s0312|apps/yichen-maintenance/src/updates/github.rs|rust:items:fn.access_token,fn.authorize,fn.reference,fn.refresh_once,fn.store_tokens,fn.token_response,struct.Tokens
s0313|apps/yichen-maintenance/src/updates/package.rs|rust:module
s0314|apps/yichen-maintenance/src/tree.rs|rust:items:fn.atomic_write_json,fn.write_atomic,fn.write_json
s0315|apps/yichen-maintenance/src/cold.rs|rust:fn:installation_digest
s0316|core/llm_core/local_deploy/sovits_runtime.py|python:module
s0317|apps/yichen-maintenance/src/managed/archive.rs|rust:module
s0318|core/beichen_hub/sovits_dependency_settings.py|python:module
s0319|core/beichen_hub/sovits_dependency_settings.py|python:assignment:CHECK_SCHEMA_VERSION
s0320|apps/yichen-maintenance/src/activation.rs|rust:items:definition.RELEASES_DIRECTORY,definition.SHORT_RELEASES_DIRECTORY,definition.SHORT_SLOT_LEN,fn.inspect_short_slot,fn.prepare_release_slot,fn.resolve_startup,fn.resource_for,fn.resource_path,fn.slot_path,fn.verify_selected_release
s0321|apps/yichen-maintenance/src/transaction.rs|rust:items:fn.apply_cold_with_precommit,fn.complete_program_only_update,fn.handoff_base,fn.require_owned_pending,fn.retain_failed_pointer,fn.rollback_short_update,fn.validate_activation_plan
s0322|apps/yichen-maintenance/src/transaction/handoff.rs|rust:module
s0323|apps/yichen-maintenance/src/automatic_backup.rs|rust:module
s0324|apps/yichen-maintenance/src/transaction.rs|rust:items:definition.INVENTORY_FILE,definition.JOURNAL_FILE,definition.SHORT_JOURNAL,fn.journal_path,fn.read_journal,fn.save_journal,fn.verify_snapshot,struct.BackupInventory
s0325|apps/yichen-maintenance/src/manifest.rs|rust:items:fn.classify_program_only_transition,fn.valid_program_path,struct.ReleaseActivation
s0326|apps/yichen-maintenance/src/installer_upgrade.rs|rust:items:fn.finish_automatic_backup,struct.InstallerUpgradeResult
s0327|apps/yichen-maintenance/src/tree.rs|rust:items:fn.atomic_write_json,fn.durable_write_bytes,fn.durable_write_json,fn.write_atomic
s0328|apps/yichen-maintenance/src/install.rs|rust:items:fn.copy_private_program,fn.install,fn.install_fresh
s0329|apps/yichen-maintenance/src/managed/archive/python_tar.rs|rust:items:fn.extract_python_tar,fn.member,fn.walk
s0330|apps/yichen-maintenance/src/dependencies.rs|rust:items:fn.inspect_scope,struct.ArtifactStatus,struct.DependencyReport"""


def _format_shape(descriptor: dict) -> str:
    return descriptor["kind"] + ("(" + ",".join(field["name"] + ":" + _format_shape(field["descriptor"])
        for field in descriptor["fields"]) + ")" if descriptor["kind"] == "tuple" else "")


def _format_binding_shape(descriptor: dict) -> str:
    kind = descriptor["kind"]
    if kind == "tuple":
        return kind + "(" + ",".join(field["name"] + ":" + _format_binding_shape(field["descriptor"])
                                     for field in descriptor["fields"]) + ")"
    return kind + ("[" + ",".join(descriptor["source_bindings"]) + "]" if "source_bindings" in descriptor else "")


def validate_catalog_coverage(catalog: dict) -> None:
    actual = ["|".join([owner["owner"] + "/" + leaf["leaf_id"], leaf["root_binding"]["root_id"],
        leaf["scope_binding"], leaf["parent"] or "-", ",".join(leaf["dependencies"]),
        ",".join(leaf["codec_bindings"]), _format_shape(leaf["format_descriptor"]), leaf["admission_status"],
        ",".join(leaf["root_binding"]["paths"]), ",".join(leaf["writer_bindings"]), ",".join(leaf["reader_bindings"]),
        ",".join(leaf["probe_binding"]["reader_bindings"]), _format_binding_shape(leaf["format_descriptor"]), leaf["preservation"],
        ",".join(leaf["root_binding"]["construction_sources"])])
        for owner in catalog["owners"] for leaf in owner["leaves"]]
    sources = ["|".join([source["source_id"], source["path"], source["selector"]]) for source in catalog["source_bindings"]]
    _catalog_require(actual == _CATALOG_REQUIRED_LEAVES.splitlines(), "incomplete audited owner/leaf/root/codec footprint")
    _catalog_require(sources == _CATALOG_REQUIRED_SOURCES.splitlines(), "source selector differs from audited producer footprint")
    roots = ["|".join([root["root_id"], root["backup_scope"], root["path_template"], ",".join(root["construction_sources"])])
        for root in catalog["roots"]]
    _catalog_require(roots == _CATALOG_REQUIRED_ROOTS.splitlines(), "physical root declaration mismatch")
    runtime_formats = {leaf["leaf_id"]: leaf["format_descriptor"] for owner in catalog["owners"]
        if owner["owner"] == "yichen.runtime" for leaf in owner["leaves"]}
    for leaf, reads, writes in (("active-release", [1, 2], [1, 2]),
                                ("maintenance-journal", [1, 2, 3], [2, 3]),
                                ("maintenance-pending", [1], [1])):
        descriptor = runtime_formats[leaf]
        _catalog_require(descriptor["read_versions"] == reads and descriptor["write_versions"] == writes,
            f"Versioned maintenance control differs from the admitted contract: {leaf}")
    backup_formats = {field["name"]: field["descriptor"] for field in runtime_formats["installer-backup"]["fields"]}
    for field, versions in (("journal", [2, 3]), ("certificate", [1]), ("owner", [1]), ("result", [1])):
        descriptor = backup_formats[field]
        _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == versions,
            f"Automatic backup must retain its exact control versions: {field}")
    check_cache = next(leaf for owner in catalog["owners"] if owner["owner"] == "yichen.maintenance"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "check-cache")["format_descriptor"]
    record = next(field["descriptor"] for field in check_cache["fields"] if field["name"] == "record")
    _catalog_require(record["read_versions"] == record["write_versions"] == [1],
        "The derived dependency check cache must keep its outer V1 record")
    transaction = next(leaf for owner in catalog["owners"] if owner["owner"] == "yichen.llm_workbench"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "transactions")["format_descriptor"]
    _catalog_require(transaction["read_versions"] == ["2.0", "2.1"] and transaction["write_versions"] == ["2.0", "2.1"],
        "Workbench transaction reader and writer sets must include actual 2.1 events")
    submitted = next(leaf for owner in catalog["owners"] if owner["owner"] == "yichen.transfer"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "submitted-media")["format_descriptor"]
    _catalog_require(submitted["read_versions"] == [1, 2, 3] and submitted["write_versions"] == [2, 3],
        "Submitted media must retain V1/V2 reads, V2 meme/selected writes and explicit V3 generated-chart writes")
    memes = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.memes"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "catalog-and-json")["format_descriptor"]
    database = next(field["descriptor"] for field in memes["fields"] if field["name"] == "database")
    _catalog_require(database["read_versions"] == database["write_versions"] == [1],
        "Meme catalogue schema 1 must not relabel the unversioned empty predecessor as a readable numbered format")
    for owner in catalog["owners"]:
        if owner["owner"] == "yichen.annotations":
            for leaf in owner["leaves"]:
                descriptor = leaf["format_descriptor"]
                _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == [1],
                    "Annotation body and independent object snapshots must retain their actual V1 contract")
    notebook = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.notebook")
    notebook_formats = {leaf["leaf_id"]: leaf["format_descriptor"] for leaf in notebook["leaves"]}
    # Store migration does not change the independent JSON, snapshot or portable versions.
    notebook_versions = {
        "sqlite": ([1, 2], [2]),
        "body-codecs/canvas": ([1], [1]),
        "body-codecs/page_unit": ([1], [1]),
        "native-portable/document_version": ([1], [1]),
        "native-portable/format": (["yichen-notebook"], ["yichen-notebook"]),
        "native-portable/version": ([1], [1]),
        "office-record": ([1], [1]),
        "office-recovery-intent": ([1], [1]),
        "office-body-codecs/format": (["yichen.office"], ["yichen.office"]),
        "office-body-codecs/format_version": ([1], [1]),
        "office-body-codecs/deck/engine_id": (["yichen.finite-deck"], ["yichen.finite-deck"]),
        "office-body-codecs/deck/engine_version": (["1.0.0"], ["1.0.0"]),
        "office-body-codecs/deck/snapshot_version": ([1], [1]),
        "office-body-codecs/workbook/engine_id": (["univer.sheets"], ["univer.sheets"]),
        "office-body-codecs/workbook/engine_version": (["1.2.0"], ["1.2.0"]),
        "office-body-codecs/workbook/snapshot_version": ([1], [1]),
        "office-native-portable/format": (["yichen.office"], ["yichen.office"]),
        "office-native-portable/format_version": ([1], [1]),
    }
    for path, (reads, writes) in notebook_versions.items():
        leaf, *fields = path.split("/")
        descriptor = notebook_formats[leaf]
        for name in fields:
            descriptor = next(field["descriptor"] for field in descriptor["fields"] if field["name"] == name)
        _catalog_require(descriptor["read_versions"] == reads and descriptor["write_versions"] == writes,
            f"Notebook independent version sets differ from the audited owner contract: {path}")
    source_session = next(leaf for leaf in notebook["leaves"] if leaf["leaf_id"] == "source-session")
    _catalog_require(source_session["format_descriptor"] == {"kind": "external_format",
        "name": "DOCX/PDF/XLSX/PPTX/ycnote/ycoffice; source owner lease-CAS; PPTX read/copy only"},
        "Notebook original-source declaration must not claim a durable session or PPTX original-file roundtrip")
    container = next(leaf for owner in catalog["owners"] if owner["owner"] == "yichen.component_user_data"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "document-container")["format_descriptor"]
    _catalog_require(container["read_versions"] == container["write_versions"] == [1],
        "Standard document container path correction is not a format migration")
    reader = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.research_reader")
    reader_formats = {leaf["leaf_id"]: leaf["format_descriptor"] for leaf in reader["leaves"]}
    for leaf_id, version in {"state": 3, "task-owner": 3, "task-target": 1, "task-baseline": 1,
                             "task-history": 1, "correction-reference": 1, "correction-source-projection": 1}.items():
        descriptor = reader_formats[leaf_id]
        _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == [version],
            f"Reader current baseline rejects unpublished prototypes and invented versions: {leaf_id}")
    _catalog_require(reader_formats["saved-reading-session"] == {"kind": "literal",
        "read_versions": ["reading-session-v1"], "write_versions": ["reading-session-v1"],
        "source_bindings": ["s0158"]}, "Saved reader files retain the independent complete V1 session contract")
    finalization = next(leaf for owner in catalog["owners"] if owner["owner"] == "yichen.component_user_data"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "caller-handoff-finalization")["format_descriptor"]
    _catalog_require(finalization["read_versions"] == finalization["write_versions"] == [1],
        "Caller finalization records are live business V1 facts, not restored Task authority")
    retirement = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.governance"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "pending-credential-retirements")["format_descriptor"]
    _catalog_require(retirement["read_versions"] == retirement["write_versions"] == [1],
        "Governance pending public references retain their independent V1 contract, not a database or protected-secret migration")
    for owner_id, leaf_id in (("beichen.settings", "search-channels"), ("yichen.llm_workbench", "web-management")):
        descriptor = next(leaf for owner in catalog["owners"] if owner["owner"] == owner_id
            for leaf in owner["leaves"] if leaf["leaf_id"] == leaf_id)["format_descriptor"]
        _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == ["1.0"],
            "Search owner schemas remain 1.0; backend retirement is not an undeclared format upgrade")
    documents = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.documents"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "ordinary-text")
    _catalog_require(documents["format_descriptor"] == {"kind": "external_format",
        "name": "UTF-8 ordinary text; optional BOM and preserved newlines; no versioned container"},
        "Personal documents are external text bytes, not an instance-owned versioned container")


if __name__ == "__main__":
    raise SystemExit(main())
