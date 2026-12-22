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
REVIEWED_SHORT_SLOT_MODULE = "apps/yichen-maintenance/src/manifest/p17_bootstrap.rs"
REVIEWED_SHORT_SLOT_INCLUDES = {
    "../../../../architecture/release_schema_matrix.json",
    "../../../../architecture/sidecar_schema_matrix.json",
    "../../../../architecture/reviewed_browser_module_v2_upgrade_sources.json",
    "../../../../architecture/reviewed_short_slot_upgrade_sources.json",
    "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_4.json",
    "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_5.json",
    "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_6.json",
    "../../../../architecture/reviewed_short_slot_upgrade_sources_0_1_7.json",
}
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
    failures.extend(browser_switch_localfiles_migration_failures())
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
    "INSTALLATION": "maintenance_control", "INSTALLATION_PARENT": "maintenance_control",
    "RESOURCE_DATA": "external_preserve",
    "WEBVIEW": "external_preserve", "APP_LOCAL": "external_preserve",
    "USER_ORIGINALS": "external_preserve", "OS_PROTECTED": "os_protected_store",
    "OWNER_INJECTED": "external_preserve", "MAINTENANCE_BACKUP": "external_preserve",
    "COMMAND_WORKBENCH": "external_preserve", "MANAGED_INSTALLATION": "external_preserve",
    "OFFICIAL_CLI_PROFILES": "external_preserve",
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
                        "binding", "owner", "session", "provider", "id", "storage_key", "filename", "account", "prefix",
                        "credential_id", "credential_revision", "owner_sha256", "binding_sha256", "namespace"}
CATALOG_NAMESPACE_PATHS = {
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json",
}
CATALOG_PREFIX_PATH = "conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/{id}.json"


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
            and ("prefix" not in placeholders or value == CATALOG_PREFIX_PATH)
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
    production = []
    index = 0
    while index < len(tokens):
        body = index + len(marker)
        if body < len(tokens) and tokens[index:body] == marker:
            if tokens[body] == "{":
                index = _group_end(tokens, body) + 1
                continue
            if tokens[body] == ";":
                index = body + 1
                continue
        production.append(tokens[index])
        index += 1
    return production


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
    if isinstance(value, tuple):
        value = list(value)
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
            result["value"] = _source_literal(value)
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
        reviewed_json = []
        for input_tokens_part in input_tokens:
            for index in range(len(input_tokens_part) - 4):
                if input_tokens_part[index:index + 3] != ["include_str", "!", "("]:
                    continue
                if input_tokens_part[index + 4] != ")" or not input_tokens_part[index + 3].startswith('"'):
                    raise ValueError("persistence include_str requires an explicit relative source literal")
                relative = json.loads(input_tokens_part[index + 3])
                included_path = (path.parent / relative).resolve()
                if (path == ROOT / REVIEWED_SHORT_SLOT_MODULE and path.resolve() == path
                        and relative in REVIEWED_SHORT_SLOT_INCLUDES
                        and included_path == ROOT / "architecture" / Path(relative).name):
                    if included_path.stat().st_size > 64 * 1024:
                        raise ValueError("reviewed short-slot upgrade registry exceeds bound")
                    reviewed_json.append({"path": relative, "document": included_path.read_text(encoding="utf-8")})
                    continue
                if (not included_path.is_relative_to(ROOT) or included_path.suffix != ".sql"
                        or not _source_path(included_path.relative_to(ROOT).as_posix())):
                    raise ValueError("persistence include_str must be an explicit workspace SQL source")
                included.append({"path": relative, "ddl": included_path.read_text(encoding="utf-8").replace("\r\n", "\n")})
        projection = {"tokens": selected, "constant_dependencies": dependencies, "included_sql": included}
        if reviewed_json:
            projection["included_reviewed_json"] = reviewed_json
        normalized = json.dumps(projection, separators=(",", ":"), ensure_ascii=False)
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


def browser_switch_localfiles_migration_failures() -> list[str]:
    # The migration ledger checks already-applied SQL. It cannot authenticate
    # the two still-pending local-files migrations on a predecessor at V18.
    reviewed = (
        ("storage.rs", "rust:items:fn.local_files_migration_set", "9603825cab8da632c38b095fd41fc28eebe92a9f6b168300a2ada87f21814da4"),
        ("recycle_purge_schema.rs", "rust:definition:PURGE_ORDER_SQL", "a3f916ec5c0d4841f43c7ee1a99a981347bacf669036413bc8a8766064e591f1"),
        ("entity_effects.rs", "rust:definition:RECYCLE_EXCLUSION_LOOKUP_SQL", "20cca986093f1eca6e0b93a3bc3b21aee9d05744989b62b9806df0e9f7976d6c"),
    )
    source = ROOT / "crates/yichen-local-files/src"
    failures = []
    for path, selector, digest in reviewed:
        try:
            actual = source_snapshot(source / path, selector)
        except (OSError, ValueError) as error:
            failures.append(f"reviewed browser cutover local-files migration unavailable: {path} {selector}: {error}")
        else:
            if actual != {"sha256": digest}:
                failures.append(f"reviewed browser cutover local-files migration changed: {path} {selector}")
    return failures


def persistent_catalog_failures() -> list[str]:
    try:
        catalog = validate_persistent_catalog(json.loads(PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8")))
        validate_catalog_coverage(catalog)
        inactive_failures = uncomposed_codec_admission_failures(catalog)
        if inactive_failures:
            return inactive_failures
        actual = catalog_source_snapshots(catalog)
        failures = []
        for binding in catalog["source_bindings"]:
            expected = {key: binding[key] for key in ("sha256", "value") if key in binding}
            if actual[binding["source_id"]] != expected:
                failures.append(f"persistent owner catalog unavailable or invalid: persistent catalog source codec changed: {binding['source_id']} ({binding['path']} {binding['selector']})")
        return failures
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
_CATALOG_REQUIRED_LEAVES = """beichen.conversation_history/beichen|BEICHEN|identity_sidecar|-|leaf:beichen.runtime_state/sqlite|s0078,s0688,s0689,s0690|unversioned_codec|same_contract_only|runtime_state/beichen_hub/conversation_history.sqlite3|s0078,s0688,s0689,s0690,s0691|s0078,s0688,s0689,s0690,s0692,s0694,s0715|s0078,s0688,s0689,s0690,s0692,s0694,s0715|unversioned_codec|pending_responsibility|s0078
beichen.conversation_history/framework|BEICHEN|identity_sidecar|-|leaf:beichen.runtime_state/sqlite|s0078,s0331,s0723,s0724,s0726|unversioned_codec|same_contract_only|runtime_state/beichen_hub/framework_conversation_history.sqlite3|s0078,s0331,s0723,s0724,s0725|s0078,s0331,s0723,s0724,s0725,s0726|s0078,s0331,s0723,s0724,s0725,s0726|unversioned_codec|pending_responsibility|s0078,s0331,s0723
beichen.conversation_history/original-attachment-recovery|BEICHEN|workspace|-|leaf:beichen.conversation_history/beichen,leaf:beichen.runtime_state/sqlite,leaf:yichen.transfer/submitted-media|s0670,s0671|unversioned_codec|same_contract_only|runtime_state/beichen_hub/conversation_original_cache.sqlite3,runtime_state/beichen_hub/conversation_original_cache.sqlite3-journal|s0670,s0671|s0670,s0671,s0715|s0670,s0671,s0715|unversioned_codec|pending_responsibility|s0247,s0465,s0671
beichen.data_chart/external-source-lifecycle|BEICHEN|identity_sidecar|source-manifest|leaf:beichen.data_chart/source-manifest|s0262,s0263|integer|same_contract_only|artifacts/data-chart/{hash}/.external-source-lifecycle.v1.json|s0262,s0263,s0432|s0262,s0263|s0262,s0263|integer[s0433]|pending_responsibility|s0262,s0263,s0432
beichen.data_chart/source-files|BEICHEN|identity_sidecar|source-manifest|leaf:beichen.data_chart/source-manifest|s0262,s0263|opaque_bytes|same_contract_only|artifacts/data-chart/{hash}/disclosure.jsonl,artifacts/data-chart/{hash}/outputs/{session}/{file},artifacts/data-chart/{hash}/sessions/{session}.json,artifacts/data-chart/{hash}/sources/{hash}.json|s0262,s0263|s0262,s0263|s0262,s0263|opaque_bytes|pending_responsibility|s0262,s0263
beichen.data_chart/source-manifest|BEICHEN|identity_sidecar|-|leaf:yichen.transfer/submitted-media|s0262,s0263|integer|same_contract_only|artifacts/data-chart/{hash}/.chart-sources.v1.json|s0262,s0263|s0262,s0263|s0262,s0263|integer[s0262]|pending_responsibility|s0262,s0263
beichen.design/workspace-layout|BEICHEN|identity_sidecar|-||s0140|integer|same_contract_only|runtime_state/beichen_hub/xingshi_design_workspace.json|s0140|s0140|s0140|integer[s0140]|authoritative|s0140
beichen.documents/ordinary-text|BEICHEN|identity_sidecar|-||s0250,s0251,s0252|external_format|same_contract_only|documents/{file}|s0250,s0251|s0250,s0251|s0250,s0251|external_format|opaque_authority|s0247,s0250,s0252,s0253
beichen.evidence/full-trace|BEICHEN|identity_sidecar|-||s0211,s0212|integer|same_contract_only|runtime_state/beichen_hub/xingshi_graph/{file}|s0211,s0212|s0211,s0212|s0211,s0212|integer[s0211]|derived_with_authority|s0211,s0212
beichen.evidence/system-events|BEICHEN|identity_sidecar|-||s0358|tuple(legacy:unversioned_codec,support:integer)|same_contract_only|runtime_state/beichen_hub/xingshi_graph/system_events/support/system_events_{id}.jsonl,runtime_state/beichen_hub/xingshi_graph/system_events/system_events_{id}.jsonl|s0358|s0358,s0361|s0358,s0361|tuple(legacy:unversioned_codec,support:integer[s0358])|derived_with_authority|s0001,s0212,s0247,s0358,s0362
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
beichen.ocr/managed-credentials|BEICHEN|identity_sidecar|-|leaf:yichen.runtime/builtin-model-assets|s0579,s0583,s0584,s0585,s0586|tuple(credential:integer,snapshots:opaque_bytes,staging:opaque_bytes)|same_contract_only|runtime_state/llm_core/ocr_model_credentials/credentials/{file},runtime_state/llm_core/ocr_model_credentials/snapshots/{id}/{hash}/{file},runtime_state/llm_core/ocr_model_credentials/staging/{id}/{file}|s0583,s0584,s0585|s0576,s0579,s0583,s0584,s0585,s0586|s0576,s0579,s0583,s0584,s0585,s0586|tuple(credential:integer[s0586],snapshots:opaque_bytes,staging:opaque_bytes)|derived_with_authority|s0576,s0579,s0584,s0585
beichen.recovery/cognition-cache|BEICHEN|identity_sidecar|-||s0082|tuple(contract:literal,database:unversioned_codec)|same_contract_only|runtime_state/beichen_hub/recovery/cognition_recovery_cache.sqlite3|s0082|s0082|s0082|tuple(contract:literal[s0082],database:unversioned_codec)|pending_responsibility|s0082
beichen.recovery/health-and-offline-fence|SYSTEM|system|-||s0085|tuple(health:integer,offline_fence:integer)|same_contract_only|xingshi-formal/{file}|s0085|s0085|s0085|tuple(health:integer[s0085],offline_fence:integer[s0085])|pending_responsibility|s0085
beichen.recovery/repair-channel|BEICHEN|identity_sidecar|-|root:OS_PROTECTED|s0086|tuple(configuration_snapshot:literal,guidance_receipt:integer,incident_context:unversioned_codec)|same_contract_only|{file}|s0086|s0086|s0086|tuple(configuration_snapshot:literal[s0086],guidance_receipt:integer[s0086],incident_context:unversioned_codec)|pending_responsibility|s0086
beichen.recovery/supervisor|DATA|data_root|-||s0084|integer|same_contract_only|sidecars/beichen-control/{person}/{file}|s0084|s0084|s0084|integer[s0084]|pending_responsibility|s0084
beichen.recovery/task-boundary|BEICHEN|identity_sidecar|-||s0083|tuple(database:unversioned_codec,row_phase:integer)|same_contract_only|runtime_state/beichen_hub/xingshi_boundary_pending.sqlite3|s0083|s0083|s0083|tuple(database:unversioned_codec,row_phase:integer[s0083])|pending_responsibility|s0083
beichen.resource_knowledge/learned-sources|BEICHEN|workspace|-|leaf:yichen.identity/profile|s0658|unversioned_codec|same_contract_only|runtime_state/beichen_hub/resource_knowledge/{hash}/learned.json|s0658|s0658,s0659|s0658,s0659|unversioned_codec|authoritative|s0001,s0658,s0659,s0661
beichen.resource_knowledge/settings|BEICHEN|workspace|-|leaf:yichen.identity/profile|s0660|unversioned_codec|same_contract_only|runtime_state/beichen_hub/resource_knowledge/{hash}/settings.json|s0659,s0660|s0659,s0660|s0659,s0660|unversioned_codec|authoritative|s0001,s0659,s0661
beichen.resource_knowledge/unverified-writes|BEICHEN|workspace|-|leaf:beichen.runtime_state/sqlite,root:DATA|s0658|unversioned_codec|same_contract_only|runtime_state/beichen_hub/resource_knowledge/{hash}/unverified-writes/knowledge_{id}.json|s0658|s0658,s0659|s0658,s0659|unversioned_codec|pending_responsibility|s0001,s0658,s0659,s0661
beichen.runtime_state/sqlite|BEICHEN|identity_sidecar|-||s0045,s0047,s0478,s0479,s0699,s0700,s0703,s0704,s0705,s0706,s0707,s0708,s0709,s0710,s0711,s0712,s0713,s0720,s0721,s0722,s0723|integer|same_contract_only|runtime_state/{file}|s0045,s0047,s0479,s0490,s0533,s0534,s0536,s0557,s0699,s0700,s0703,s0704,s0705,s0706,s0707,s0708,s0709,s0710,s0711,s0712,s0713,s0714,s0716,s0717,s0721,s0722,s0723|s0045,s0047,s0479,s0490,s0533,s0536,s0693,s0699,s0700,s0703,s0704,s0705,s0706,s0707,s0708,s0709,s0710,s0711,s0712,s0713,s0714,s0715,s0716,s0720,s0721,s0722,s0723|s0045,s0047,s0479,s0490,s0533,s0536,s0693,s0699,s0700,s0703,s0704,s0705,s0706,s0707,s0708,s0709,s0710,s0711,s0712,s0713,s0714,s0715,s0716,s0720,s0721,s0722,s0723|integer[s0045,s0046]|pending_responsibility|s0045,s0047,s0478
beichen.sequence/author-lifecycle|BEICHEN|identity_sidecar|-||s0066|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_standard_author/{file}|s0066|s0066|s0066|unversioned_codec|pending_responsibility|s0066
beichen.sequence/author-registration|BEICHEN|identity_sidecar|-|leaf:beichen.runtime_state/sqlite,leaf:yichen.conversation_framework/sequence-preference|s0065,s0412,s0518,s0519,s0531|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_standard_author/registrations.sqlite3|s0065,s0412,s0518,s0520,s0521,s0526,s0531,s0532|s0065,s0412,s0518,s0531|s0065,s0412,s0518,s0531|unversioned_codec|pending_responsibility|s0065
beichen.sequence/immutable-packages|BEICHEN|identity_sidecar|-|leaf:beichen.sequence/author-registration|s0065,s0068,s0069,s0229,s0230,s0231,s0412,s0413,s0531,s0532,s0537,s0538,s0592,s0594,s0675|tuple(manifest:integer,schema:literal,tool_manifest:integer,tool_schema:literal)|same_contract_only|runtime_state/beichen_hub/sequence_standard_author/candidates/portable_{hash}/{file},runtime_state/beichen_hub/sequence_standard_author/candidates/{id}/{file}|s0065,s0068,s0069,s0229,s0231,s0412,s0413,s0518,s0531,s0532,s0537,s0538,s0592,s0594|s0065,s0068,s0069,s0229,s0231,s0412,s0413,s0518,s0531,s0532,s0537,s0538,s0592,s0593,s0675|s0065,s0068,s0069,s0229,s0231,s0412,s0413,s0518,s0531,s0532,s0537,s0538,s0592,s0593,s0675|tuple(manifest:integer[s0068],schema:literal[s0068],tool_manifest:integer[s0069,s0230],tool_schema:literal[s0069,s0230])|authoritative|s0065,s0068,s0247,s0413
beichen.sequence/interface-library|BEICHEN|identity_sidecar|-||s0232|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_protocol_interfaces.json|s0232|s0232|s0232|unversioned_codec|authoritative|s0232
beichen.sequence/invocation-journal|BEICHEN|identity_sidecar|-||s0067|unversioned_codec|same_contract_only|runtime_state/beichen_hub/sequence_protocol_invocations.sqlite3,runtime_state/beichen_hub/sequence_protocol_invocations.sqlite3-journal,runtime_state/beichen_hub/sequence_protocol_invocations.sqlite3-shm,runtime_state/beichen_hub/sequence_protocol_invocations.sqlite3-wal|s0067|s0067|s0067|unversioned_codec|pending_responsibility|s0067,s0247
beichen.sequence/managed-mcp-admissions|BEICHEN|identity_sidecar|-||s0466,s0467,s0468,s0635,s0636|tuple(admission:unversioned_codec,materials:opaque_bytes,worker_manifest:literal)|same_contract_only|runtime_state/beichen_hub/managed_mcp/admissions/{hash}/admission_receipt.json,runtime_state/beichen_hub/managed_mcp/admissions/{hash}/admission_{hash}_receipt.json,runtime_state/beichen_hub/managed_mcp/admissions/{hash}/attempt_{hash}_receipt.json,runtime_state/beichen_hub/managed_mcp/admissions/{hash}/attempt_{hash}_started.json,runtime_state/beichen_hub/managed_mcp/admissions/{hash}/managed_mcp_server.json,runtime_state/beichen_hub/managed_mcp/admissions/{hash}/materials/{file}|s0466,s0467,s0636|s0467,s0468,s0635|s0467,s0468,s0635|tuple(admission:unversioned_codec,materials:opaque_bytes,worker_manifest:literal[s0474])|pending_responsibility|s0465,s0467,s0468
beichen.sequence/managed-mcp-operations|BEICHEN|identity_sidecar|-|leaf:beichen.sequence/managed-mcp-admissions|s0466,s0469,s0470|unversioned_codec|same_contract_only|runtime_state/beichen_hub/managed_mcp/mcpop_{id}/admission.json,runtime_state/beichen_hub/managed_mcp/mcpop_{id}/receipt.json|s0466,s0469|s0466,s0469,s0470|s0466,s0469,s0470|unversioned_codec|pending_responsibility|s0465,s0466,s0469
beichen.sequence/protocol-monitoring|BEICHEN|identity_sidecar|-|leaf:beichen.runtime_state/sqlite,leaf:beichen.sequence/invocation-journal,leaf:beichen.sequence/managed-mcp-operations|s0434,s0435,s0477,s0483,s0484|tuple(payload_schema:integer,rules_schema:integer,sqlite_application_id:integer,sqlite_user_version:integer)|same_contract_only|runtime_state/beichen_hub/sequence_protocol_monitoring.sqlite3,runtime_state/beichen_hub/sequence_protocol_monitoring.sqlite3-journal|s0434,s0435,s0439,s0477,s0480,s0481,s0482,s0483,s0484,s0485,s0493,s0544,s0547,s0548,s0549|s0434,s0435,s0440,s0477|s0434,s0435,s0440,s0477|tuple(payload_schema:integer[s0438],rules_schema:integer[s0476],sqlite_application_id:integer[s0436],sqlite_user_version:integer[s0437,s0475])|derived_with_authority|s0247,s0434,s0439
beichen.settings/automation|BEICHEN|identity_sidecar|-||s0059|unversioned_codec|same_contract_only|runtime_state/beichen_hub/automation_settings.json|s0059|s0059|s0059|unversioned_codec|authoritative|s0059
beichen.settings/framework|BEICHEN|identity_sidecar|-||s0062|unversioned_codec|same_contract_only|runtime_state/beichen_hub/framework_settings.json|s0062|s0062|s0062|unversioned_codec|authoritative|s0062
beichen.settings/hub|BEICHEN|identity_sidecar|-||s0058,s0590|unversioned_codec|same_contract_only|runtime_state/beichen_hub/hub_settings.json|s0058|s0058,s0590|s0058,s0590|unversioned_codec|authoritative|s0058
beichen.settings/model-channels|BEICHEN|identity_sidecar|-|root:OS_PROTECTED|s0121,s0373,s0374,s0375|unversioned_codec|same_contract_only|config/llm_core/channels.json|s0121,s0374,s0375,s0424,s0425|s0121,s0373,s0374,s0375,s0424,s0425|s0121,s0373,s0374,s0375,s0424,s0425|unversioned_codec|authoritative|s0121,s0247,s0372,s0374,s0424,s0425
beichen.settings/model-roles|BEICHEN|identity_sidecar|-||s0061|unversioned_codec|same_contract_only|runtime_state/beichen_hub/native_frontend.json|s0061|s0061|s0061|unversioned_codec|authoritative|s0061
beichen.settings/napcat|BEICHEN|identity_sidecar|-||s0054,s0063|literal|same_contract_only|runtime_state/beichen_hub/napcat_qq_settings.json|s0054,s0063|s0054,s0063|s0054,s0063|literal[s0054]|authoritative|s0054,s0063
beichen.settings/native-frontend|BEICHEN|identity_sidecar|model-roles||s0060|unversioned_codec|same_contract_only|runtime_state/beichen_hub/native_frontend.json|s0060|s0060|s0060|unversioned_codec|authoritative|s0060
beichen.settings/note-format-preference|BEICHEN|workspace|-|leaf:yichen.identity/profile|s0641,s0642|unversioned_codec|same_contract_only|runtime_state/beichen_hub/note-format-{hash}.json|s0641,s0642|s0641,s0642|s0641,s0642|unversioned_codec|authoritative|s0001,s0247,s0642,s0667
beichen.settings/official-cli-antigravity-policy|OFFICIAL_CLI_PROFILES|os_user|official-cli-vendor-profiles|leaf:beichen.settings/official-cli-vendor-profiles|s0682|unversioned_codec|same_contract_only|antigravity/home/.gemini/antigravity-cli/settings.json|s0682|s0682|s0682|unversioned_codec|derived_with_authority|s0681,s0682,s0687
beichen.settings/official-cli-settings|BEICHEN|identity_sidecar|-||s0680|unversioned_codec|same_contract_only|runtime_state/official_cli_agents/settings.v1.json|s0680,s0683|s0680,s0683,s0684,s0685,s0686|s0680,s0683|unversioned_codec|authoritative|s0001,s0247,s0573,s0661,s0680,s0683,s0684,s0686
beichen.settings/official-cli-vendor-profiles|OFFICIAL_CLI_PROFILES|os_user|-||s0682|external_format|same_contract_only|antigravity/home,claude_code/config,claude_code/home,codex/config,codex/home|s0682|s0682|s0682|external_format|opaque_authority|s0681,s0682,s0687
beichen.settings/persona|BEICHEN|identity_sidecar|-||s0054,s0055|literal|same_contract_only|runtime_state/beichen_hub/beichen_persona.json,runtime_state/beichen_hub/beichen_persona.previous-1.json,runtime_state/beichen_hub/beichen_persona.previous-2.json|s0054,s0055|s0054,s0055|s0054,s0055|literal[s0054]|authoritative|s0054,s0055
beichen.settings/persona-governed-apply|BEICHEN|identity_sidecar|persona|leaf:beichen.settings/persona|s0366,s0367|integer|same_contract_only|runtime_state/beichen_hub/beichen_persona.governed-apply/pending.v1.json,runtime_state/beichen_hub/beichen_persona.governed-apply/{file}|s0366,s0367|s0366,s0367|s0366,s0367|integer[s0366]|pending_responsibility|s0366
beichen.settings/personality-model|BEICHEN|identity_sidecar|-||s0056|literal|same_contract_only|runtime_state/beichen_hub/personality_model.json|s0056|s0056|s0056|literal[s0056,s0057]|authoritative|s0056
beichen.settings/search-channels|BEICHEN|identity_sidecar|-||s0248|literal|same_contract_only|runtime_state/beichen_hub/search_channels.json|s0248,s0424,s0425|s0248,s0403,s0424,s0425|s0248,s0424,s0425|literal[s0249,s0558]|authoritative|s0247,s0248,s0372,s0401,s0424,s0425
beichen.settings/vision|OWNER_INJECTED|portable|-|root:OWNER_INJECTED|s0064|integer|not_composed|vision-control/.runtime/settings.json|s0064|s0064|s0064|integer[s0064]|authoritative|s0226
beichen.tools/registration-and-packages|BEICHEN|identity_sidecar|-|leaf:beichen.runtime_state/sqlite,leaf:beichen.sequence/immutable-packages,leaf:yichen.conversation_framework/sequence-preference|s0069,s0229,s0230,s0518,s0519,s0537,s0538,s0592,s0593,s0595|tuple(database:unversioned_codec,manifest:integer,schema:literal)|same_contract_only|runtime_state/beichen_hub/tool_packages/{file}|s0069,s0229,s0230,s0518,s0520,s0521,s0523,s0524,s0525,s0526,s0528,s0529,s0537,s0538,s0592,s0595|s0069,s0229,s0230,s0518,s0529,s0537,s0538,s0592,s0593,s0595|s0069,s0229,s0230,s0518,s0529,s0537,s0538,s0592,s0593,s0595|tuple(database:unversioned_codec,manifest:integer[s0069],schema:literal[s0069])|pending_responsibility|s0069
beichen.workbench_delivery/sqlite|DATA|data_root|-||s0081|unversioned_codec|same_contract_only|runtime_state/beichen_hub/workbench_deliveries.sqlite3|s0081,s0539,s0540,s0542|s0081,s0540,s0541,s0543|s0081,s0540|unversioned_codec|pending_responsibility|s0081
yichen.ai_avatar/avatar-settings|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0204|unversioned_codec|same_contract_only|localStorage/ai-avatar/{id}|s0204|s0204|s0204|unversioned_codec|authoritative|s0204
yichen.annotations/body|IDENTITY|person|-||s0128,s0244|integer|same_contract_only|annotations/{component}/{id}.v1.json|s0128,s0244|s0128,s0244|s0128,s0244|integer[s0246]|pending_responsibility|s0128
yichen.annotations/local-object|IDENTITY|person|-||s0128,s0243,s0244,s0245|integer|same_contract_only|annotations/{component}/objects/{hash}.v1.json|s0243,s0244|s0128,s0243,s0244,s0245|s0128,s0243,s0244,s0245|integer[s0246]|pending_responsibility|s0128,s0243,s0245
yichen.browser_service/artifacts|IDENTITY|person|-|root:WEBVIEW|s0134|integer|same_contract_only|browser-module-v2/browser-service/artifacts/{file}|s0134|s0134|s0134|integer[s0134]|pending_responsibility|s0134,s0363,s0364
yichen.browser_service/module-ownership|IDENTITY|person|-||s0363|integer|same_contract_only|browser-module-v2/browser-owner-v1.json,browser-module-v2/browser-service/browser-owner-v1.json|s0363|s0363|s0363|integer[s0363]|authoritative|s0363
yichen.browser_service/module-profile|IDENTITY|person|module-ownership|leaf:yichen.browser_service/module-ownership,root:WEBVIEW|s0363|external_format|same_contract_only|browser-module-v2/profile/{file}|s0363|s0363|s0363|external_format|pending_responsibility|s0363
yichen.browser_service/operations|IDENTITY|person|-|root:WEBVIEW|s0133|integer|same_contract_only|browser-module-v2/browser-service/operations-v2/{file}|s0133|s0133|s0133|integer[s0133]|pending_responsibility|s0133,s0363,s0364
yichen.browser_service/recipes|IDENTITY|person|-|root:WEBVIEW|s0132|integer|same_contract_only|browser-module-v2/browser-service/managed-recipes.v1.json|s0132|s0132|s0132|integer[s0132]|pending_responsibility|s0132,s0363,s0364
yichen.browser_service/retired-legacy|IDENTITY|person|-||s0365|external_format|same_contract_only|.browser-profile-retired-v1/{file},.browser-service-retired-v1/{file},browser-profile/{file},browser-service/{file}|s0365|s0365|s0365|external_format|authoritative|s0365
yichen.browser_service/settings|IDENTITY|person|-|root:WEBVIEW|s0131|integer|same_contract_only|browser-module-v2/browser-service/site-ai-policy.json|s0131|s0131|s0131|integer[s0131]|pending_responsibility|s0131,s0363,s0364
yichen.component_instance/activation|IDENTITY|person|-||s0454|integer|same_contract_only|components/activation-v1.json|s0453,s0454|s0453,s0454|s0453,s0454|integer[s0455]|authoritative|s0453,s0454
yichen.component_instance/blank-declarations|IDENTITY|workspace|-|leaf:yichen.component_user_data/local-raw-files|s0591|unversioned_codec|same_contract_only|components/blank-declarations-v1-{hash}.json|s0591|s0591|s0591|unversioned_codec|authoritative|s0453,s0591
yichen.component_instance/blank-staging|IDENTITY|person|blank-declarations||s0591|opaque_bytes|same_contract_only|components/.blank-{id}.tmp|s0591|s0591|s0591|opaque_bytes|pending_responsibility|s0453,s0591
yichen.component_instance/browser-profile|DATA|instance|-|leaf:yichen.component_instance/profile-registration,leaf:yichen.component_instance/profile-release|s0259,s0287,s0290,s0291,s0292,s0293|external_format|same_contract_only|module-staging/component-realms/managed-v1/local-{id}/{file}|s0291,s0293|s0259,s0287,s0290,s0291,s0292|s0259,s0287,s0290,s0291,s0292|external_format|pending_responsibility|s0286,s0287,s0290,s0291,s0293
yichen.component_instance/inspiration-sessions|IDENTITY|instance|-|leaf:yichen.component_instance/activation,leaf:yichen.component_instance/metadata|s0456,s0458|integer|same_contract_only|components/inspiration-sessions/{id}.json|s0453,s0456,s0458,s0553,s0554|s0453,s0456,s0458,s0553,s0554|s0453,s0456,s0458,s0553,s0554|integer[s0457]|pending_responsibility|s0453,s0456
yichen.component_instance/metadata|IDENTITY|instance|-||s0156,s0216,s0217|integer|same_contract_only|components/instances-v2.json,components/instances-v2.recovery.json|s0156,s0216,s0217|s0156,s0216,s0217|s0156,s0216,s0217|integer[s0156,s0157]|authoritative|s0156
yichen.component_instance/profile-registration|DATA|instance|-||s0287,s0290,s0291,s0293|literal|same_contract_only|module-staging/component-realms/managed-v1/local-{id}.registration-v1.json|s0287,s0290,s0291,s0293|s0287,s0291|s0287,s0290,s0291|literal[s0288]|pending_responsibility|s0286,s0287,s0290
yichen.component_instance/profile-release|DATA|instance|-|leaf:yichen.component_instance/profile-registration|s0259,s0287,s0290,s0291,s0292|literal|same_contract_only|module-staging/component-realms/managed-v1/local-{id}.release-v1.json|s0287,s0290,s0291,s0292|s0259,s0287,s0291|s0287,s0290,s0291,s0292|literal[s0289]|pending_responsibility|s0286,s0287,s0290
yichen.component_user_data/atomic-replacement|IDENTITY|instance|local-raw-files||s0151|opaque_bytes|same_contract_only|component-user-data/{component}/__yichen_backup_{id}.tmp,component-user-data/{component}/__yichen_write_{id}.tmp,component-user-data/{component}/{file}/__yichen_backup_{id}.tmp,component-user-data/{component}/{file}/__yichen_write_{id}.tmp|s0151|s0151|s0151|opaque_bytes|pending_responsibility|s0151
yichen.component_user_data/caller-handoff-finalization|IDENTITY|instance|local-raw-files|leaf:yichen.component_user_data/document-container|s0151,s0275,s0276,s0277,s0278,s0280|integer|same_contract_only|component-user-data/{component}/{file}/handoff-finalization/{id}.json|s0151,s0275,s0277,s0278|s0151,s0275,s0276,s0277,s0280|s0151,s0275,s0276,s0277,s0280|integer[s0275]|pending_responsibility|s0151,s0275,s0277
yichen.component_user_data/document-container|IDENTITY|instance|local-raw-files|leaf:yichen.component_user_data/member-projection|s0151,s0153,s0155,s0277,s0278,s0279|integer|same_contract_only|component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin,component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json,component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json|s0151,s0153,s0155,s0278|s0151,s0153,s0155,s0277,s0279|s0151,s0153,s0155,s0277,s0279|integer[s0153,s0154,s0279]|authoritative|s0153,s0155
yichen.component_user_data/local-raw-files|IDENTITY|instance|-||s0151|opaque_bytes|same_contract_only|component-user-data/{component}/{file}|s0151|s0151|s0151|opaque_bytes|opaque_authority|s0151,s0453
yichen.component_user_data/member-projection|IDENTITY|member_projection|-||s0151,s0152|opaque_bytes|same_contract_only|component-member-projections-v1/{workspace}/{member_hex}/{component}/user-data/{file},m2/{storage_key}/user-data/{file}|s0151,s0152|s0151,s0152|s0151,s0152|opaque_bytes|opaque_authority|s0151,s0152
yichen.conversation_framework/agent-relationships|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue|s0384,s0409,s0599|unversioned_codec|same_contract_only|conversation_framework/agents/agents-{id}.json|s0384,s0409,s0410,s0599|s0384,s0409,s0599|s0384,s0409,s0599|unversioned_codec|pending_responsibility|s0377,s0381,s0384
yichen.conversation_framework/attachment-copies|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/attachment-records|s0386|opaque_bytes|same_contract_only|conversation_attachments/copies/{id}/{file}|s0386|s0386|s0386|opaque_bytes|opaque_authority|s0377,s0386
yichen.conversation_framework/attachment-records|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,root:USER_ORIGINALS|s0382,s0386|unversioned_codec|same_contract_only|conversation_attachments/records/{id}/events.jsonl|s0382,s0386,s0408|s0382,s0386|s0382,s0386|unversioned_codec|pending_responsibility|s0377,s0386
yichen.conversation_framework/compaction-preference|WORKBENCH|identity_sidecar|-||s0559,s0562,s0564|unversioned_codec|same_contract_only|conversation_framework/interactive-compaction.v1.json|s0530,s0559,s0564|s0530,s0559,s0564|s0530,s0559,s0564|unversioned_codec|authoritative|s0377,s0559
yichen.conversation_framework/composer-drafts|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue|s0630|integer|same_contract_only|conversation_framework/composer-drafts-v1.json|s0630|s0630|s0630|integer[s0630]|pending_responsibility|s0381,s0630
yichen.conversation_framework/design-documents|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue|s0727,s0731,s0738,s0739|tuple(sqlite_application_id:integer,sqlite_user_version:integer)|same_contract_only|conversation_framework/design_documents/documents-v1.sqlite3,conversation_framework/design_documents/documents-v1.sqlite3-journal|s0408,s0530,s0727,s0731,s0732,s0738,s0739|s0530,s0727,s0730,s0731,s0732,s0738,s0739|s0530,s0727,s0730,s0731,s0732,s0738,s0739|tuple(sqlite_application_id:integer[s0728],sqlite_user_version:integer[s0729])|pending_responsibility|s0377,s0727,s0731,s0733
yichen.conversation_framework/directory-and-permissions|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/agent-relationships,leaf:yichen.conversation_framework/history-and-queue,leaf:yichen.conversation_framework/project-archive-skill-draft,leaf:yichen.conversation_framework/project-directory-grants,root:IDENTITY|s0378,s0380,s0407,s0565,s0566,s0595,s0596,s0598,s0599,s0600,s0601,s0602,s0603,s0605,s0697,s0698|integer|same_contract_only|conversation_framework/directory.json|s0378,s0380,s0407,s0566,s0596,s0598,s0599,s0603,s0697,s0698,s0730|s0378,s0380,s0407,s0595,s0596,s0598,s0599,s0603,s0605,s0697,s0698,s0730|s0378,s0380,s0407,s0595,s0596,s0598,s0599,s0603,s0605,s0697,s0698,s0730|integer[s0379]|pending_responsibility|s0377,s0378,s0381
yichen.conversation_framework/engineering-backups|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue,leaf:yichen.conversation_framework/project-directory-grants,root:USER_ORIGINALS|s0405|tuple(metadata:integer,original:opaque_bytes)|same_contract_only|conversation_engineering_backups/{id}/{hash}.bin,conversation_engineering_backups/{id}/{hash}.json|s0405,s0406,s0408|s0405,s0406,s0423|s0405,s0406,s0423|tuple(metadata:integer[s0411],original:opaque_bytes)|pending_responsibility|s0377,s0405,s0406
yichen.conversation_framework/history-and-queue|WORKBENCH|identity_sidecar|-|leaf:beichen.sequence/author-registration,leaf:beichen.sequence/managed-mcp-operations,leaf:beichen.tools/registration-and-packages,leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/sequence-preference|s0382,s0383,s0399,s0400,s0471,s0472,s0473,s0519,s0522,s0527,s0599,s0606,s0617,s0618,s0673,s0678,s0679,s0695,s0696,s0701,s0702|integer|same_contract_only|conversation_framework/history/{id}/events.jsonl|s0382,s0383,s0399,s0400,s0471,s0472,s0473,s0519,s0522,s0527,s0535,s0599,s0606,s0617,s0618,s0678,s0679,s0695,s0696,s0701|s0382,s0383,s0399,s0400,s0471,s0472,s0519,s0522,s0527,s0599,s0606,s0617,s0673,s0678,s0679,s0702|s0382,s0383,s0399,s0400,s0471,s0472,s0519,s0522,s0527,s0599,s0606,s0617,s0673,s0678,s0679,s0702|integer[s0672]|pending_responsibility|s0377,s0381,s0382
yichen.conversation_framework/mcp-attempts|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/mcp-registrations|s0393|unversioned_codec|same_contract_only|conversation_plugin_mcp/attempts/{hash}.json||s0393|s0393|unversioned_codec|historical_readonly|s0377,s0391,s0393
yichen.conversation_framework/mcp-registrations|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/plugins,root:USER_ORIGINALS|s0391|integer|same_contract_only|conversation_plugin_mcp/registrations.json||s0391|s0391|integer[s0392]|historical_readonly|s0377,s0391
yichen.conversation_framework/note-format-preference|WORKBENCH|workspace|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.identity/profile|s0641,s0643|unversioned_codec|same_contract_only|conversation_framework/note-format-{hash}.json|s0641,s0643|s0641,s0643|s0641,s0643|unversioned_codec|authoritative|s0001,s0377,s0406,s0643
yichen.conversation_framework/original-output-references|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue,leaf:yichen.conversation_framework/project-directory-grants,root:USER_ORIGINALS|s0382,s0588|unversioned_codec|same_contract_only|conversation_framework/original-output-refs/{id}/events.jsonl|s0382,s0406,s0588|s0382,s0588|s0382,s0588|unversioned_codec|pending_responsibility|s0377,s0382,s0588
yichen.conversation_framework/plugin-environments|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/plugins|s0631|unversioned_codec|same_contract_only|conversation_framework/plugin-environments.v1.json|s0631|s0631|s0631|unversioned_codec|authoritative|s0377,s0631
yichen.conversation_framework/plugin-objects|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/plugins|s0388,s0428,s0486|unversioned_codec|same_contract_only|conversation_plugins/objects/{hash}.json|s0388,s0390,s0428,s0486|s0388,s0428,s0486|s0388,s0428,s0486|unversioned_codec|opaque_authority|s0377,s0388
yichen.conversation_framework/plugin-page-data|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/plugins|s0426,s0428|integer|same_contract_only|conversation_plugins/page-data.json|s0426,s0429|s0426,s0429|s0426,s0429|integer[s0427]|authoritative|s0377,s0388,s0390,s0426,s0429
yichen.conversation_framework/plugin-workspaces|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/plugins|s0589|unversioned_codec|same_contract_only|conversation_plugins/workspaces/{id}|s0390,s0589|s0589|s0589|unversioned_codec|opaque_authority|s0377,s0388,s0390,s0589
yichen.conversation_framework/plugins|WORKBENCH|identity_sidecar|-|leaf:beichen.runtime_state/sqlite,leaf:beichen.sequence/managed-mcp-admissions,leaf:beichen.tools/registration-and-packages,leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/sequence-preference|s0388,s0390|integer|same_contract_only|conversation_plugins/catalog.json|s0388,s0390,s0487|s0388,s0390,s0487,s0494,s0495,s0496,s0511,s0512,s0513,s0514,s0515|s0388,s0390,s0487,s0494,s0495,s0496,s0511,s0512,s0513,s0514,s0515|integer[s0389]|pending_responsibility|s0377,s0388,s0390
yichen.conversation_framework/private-provider-continuation|WORKBENCH|identity_sidecar|-|leaf:beichen.settings/model-channels,leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue|s0382,s0418,s0419|unversioned_codec|same_contract_only|conversation_framework/provider_protocol/{id}/events.jsonl|s0382,s0418,s0419|s0382,s0418,s0419|s0382,s0418,s0419|unversioned_codec|pending_responsibility|s0381,s0418
yichen.conversation_framework/project-archive-skill-draft|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions|s0596,s0597,s0600,s0601,s0602,s0604|unversioned_codec|same_contract_only|project_archive_material/{id}/skill.json|s0596,s0597,s0598,s0604|s0596,s0597,s0598,s0604|s0596,s0597,s0598,s0604|unversioned_codec|authoritative|s0377,s0596,s0597
yichen.conversation_framework/project-bound-skill-archives|WORKBENCH|identity_sidecar|-|leaf:beichen.sequence/author-registration,leaf:yichen.conversation_framework/directory-and-permissions|s0638,s0639,s0640|opaque_bytes|same_contract_only|project_bound_skill_material/{id}/{hash}/skill-{id}.zip|s0639|s0639,s0640|s0639,s0640|opaque_bytes|opaque_authority|s0377,s0638,s0639,s0640
yichen.conversation_framework/project-directory-grants|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions,root:COMMAND_WORKBENCH,root:USER_ORIGINALS|s0385,s0596|integer|same_contract_only|project_directories/grants/{id}.json|s0385,s0407,s0408,s0566,s0596,s0598,s0603|s0385,s0407,s0596,s0598|s0385,s0407,s0596,s0598|integer[s0385]|authoritative|s0377,s0385
yichen.conversation_framework/project-directory-managed-external|COMMAND_WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/project-directory-grants|s0385,s0629|opaque_bytes|same_contract_only|{owner}/{id}/{file}|s0385,s0629|s0385,s0629|s0385,s0629|opaque_bytes|opaque_authority|s0377,s0385,s0627,s0628
yichen.conversation_framework/project-directory-materials|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/project-directory-grants|s0385,s0596,s0600,s0604,s0629|opaque_bytes|same_contract_only|project_directories/workspaces/{id}/{file}|s0385,s0596,s0604,s0629|s0385,s0596,s0604,s0629|s0385,s0596,s0604,s0629|opaque_bytes|opaque_authority|s0377,s0385
yichen.conversation_framework/project-directory-selected-materials|USER_ORIGINALS|identity_sidecar|-|leaf:yichen.conversation_framework/project-directory-grants|s0385,s0596,s0600,s0604,s0629|opaque_bytes|same_contract_only|{file}|s0385,s0596,s0604,s0629|s0385,s0596,s0604,s0629|s0385,s0596,s0604,s0629|opaque_bytes|opaque_authority|s0385,s0596
yichen.conversation_framework/project-pages|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions|s0637|integer|same_contract_only|conversation_framework/project-pages/{hash}.json|s0637|s0637|s0637|integer[s0637]|authoritative|s0377,s0637
yichen.conversation_framework/project-usage-retention|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/agent-relationships,leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.conversation_framework/history-and-queue|s0420,s0422|integer|same_contract_only|conversation_framework/project-usage/{id}/{id}.stage.json,conversation_framework/project-usage/{id}/{id}.usage.json|s0419,s0420,s0422|s0382,s0420,s0422|s0382,s0420,s0422|integer[s0421]|pending_responsibility|s0381,s0420
yichen.conversation_framework/schedule-occurrences|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/schedules|s0442,s0444,s0491|integer|same_contract_only|conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/{id}.json|s0441,s0443,s0444,s0492|s0441,s0443,s0444,s0492|s0441,s0443,s0444,s0492|integer[s0445]|pending_responsibility|s0377,s0441,s0444,s0446
yichen.conversation_framework/schedules|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions|s0441,s0442,s0491|integer|same_contract_only|conversation_framework/schedules.json|s0441,s0443,s0446|s0441,s0443,s0446|s0441,s0443,s0446|integer[s0447]|pending_responsibility|s0377,s0441,s0446
yichen.conversation_framework/sequence-preference|WORKBENCH|identity_sidecar|-||s0387|unversioned_codec|same_contract_only|conversation_framework/sequence-usage.v1.json|s0387,s0522,s0530|s0387,s0530|s0387,s0530|unversioned_codec|authoritative|s0377,s0387
yichen.conversation_framework/voice-receipts|WORKBENCH|identity_sidecar|-|leaf:yichen.conversation_framework/directory-and-permissions|s0394|unversioned_codec|same_contract_only|interactive_voice_receipts.sqlite3|s0394|s0394|s0394|unversioned_codec|pending_responsibility|s0394,s0395
yichen.credentials/account-grant-migration|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0186,s0187,s0233,s0234|unversioned_codec|same_contract_only|serveraccount.{binding_sha256}|s0186,s0187|s0186,s0187|s0186,s0187|unversioned_codec|authoritative|s0186,s0187
yichen.credentials/postgres-runtime|OS_PROTECTED|os_user|-||s0185|opaque_bytes|same_contract_only|postgres.runtime|s0185|s0185|s0185|opaque_bytes|authoritative|s0185
yichen.credentials/private-composer-key|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0632|opaque_bytes|same_contract_only|composer.{hash}|s0632|s0632|s0632|opaque_bytes|authoritative|s0632
yichen.desktop/browser-cutover|IDENTITY|person|layout|leaf:yichen.desktop/layout|s0139|integer|same_contract_only|layouts/{id}.layout.browser-v2.json|s0139|s0139|s0139|integer[s0139]|authoritative|s0139
yichen.desktop/browser-layout-retained|IDENTITY|person|layout|leaf:yichen.desktop/layout|s0139|opaque_bytes|same_contract_only|layouts/browser-layout-retained-v1/{file}|s0139|s0356|s0356|opaque_bytes|authoritative|s0139
yichen.desktop/layout|IDENTITY|person|-||s0137,s0139|integer|same_contract_only|layouts/{file}|s0137,s0139|s0137,s0139|s0137,s0139|integer[s0137,s0138,s0139]|authoritative|s0137,s0139
yichen.desktop/lifecycle|SYSTEM|system|-||s0136|integer|same_contract_only|desktop-lifecycle.json|s0136|s0136|s0136|integer[s0136]|authoritative|s0136
yichen.desktop/mode|SYSTEM|system|-||s0135|integer|same_contract_only|runtime-mode.a.json,runtime-mode.b.json|s0135|s0135|s0135|integer[s0135]|authoritative|s0135
yichen.desktop/private-composer|IDENTITY|person|-|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.credentials/private-composer-key|s0632|unversioned_codec|same_contract_only|private-composer-v1.sqlite3,private-composer-v1.sqlite3-journal|s0632|s0632|s0632|unversioned_codec|pending_responsibility|s0632
yichen.diagnostics/support-log|DATA|data_root|-||s0359,s0360,s0609|integer|same_contract_only|logs/yichen/support/yichen-support-{id}.jsonl|s0359|s0359,s0361,s0609|s0359,s0361,s0609|integer[s0360]|derived_with_authority|s0001,s0359,s0361
yichen.diagnostics/workbench-support-log|DATA|data_root|-||s0359,s0360,s0609|integer|same_contract_only|logs/llm_workbench/support/workbench-support-{id}.jsonl|s0359|s0359,s0361,s0609|s0359,s0361,s0609|integer[s0360]|derived_with_authority|s0001,s0359,s0361
yichen.identity/device|IDENTITY|person|-|leaf:yichen.identity/profile,root:OS_PROTECTED|s0016|tuple(license:integer,registration:integer)|same_contract_only|current.ydevice|s0016|s0016|s0016|tuple(license:integer[s0016,s0017],registration:integer[s0016,s0018])|authoritative|s0016
yichen.identity/formal-package|IDENTITY|person|-|root:OS_PROTECTED|s0009|tuple(container:integer,identity:integer,payload:integer)|same_contract_only|formal.yid|s0009|s0009|s0009|tuple(container:integer[s0009,s0010],identity:integer[s0009,s0011],payload:integer[s0009,s0012])|authoritative|s0009
yichen.identity/migration-envelope|USER_ORIGINALS|portable|-|root:OS_PROTECTED|s0023|integer|same_contract_only|{filename}|s0023|s0023|s0023|integer[s0023,s0024]|portable_import|s0023
yichen.identity/profile|IDENTITY|person|-||s0002|integer|same_contract_only|profile.json|s0002|s0002|s0002|integer[s0002,s0013]|authoritative|s0002
yichen.identity/registry|DATA|data_root|-||s0014|integer|same_contract_only|identities/catalog.json|s0014|s0014|s0014|integer[s0014,s0015]|authoritative|s0014
yichen.identity/temporary-import|USER_ORIGINALS|portable|-||s0019|tuple(container:integer,delegation:integer,payload:integer)|same_contract_only|{filename}|s0019|s0019|s0019|tuple(container:integer[s0019,s0020],delegation:integer[s0019,s0021],payload:integer[s0019,s0022])|portable_import|s0019
yichen.interconnect/connections|IDENTITY|person|-|root:OS_PROTECTED|s0037|integer|same_contract_only|interconnect/workspaces-a.json,interconnect/workspaces-b.json|s0037|s0037|s0037|integer[s0037,s0038]|authoritative|s0037
yichen.interconnect/identity-links|IDENTITY|person|-|root:OS_PROTECTED|s0035|integer|same_contract_only|interconnect/personal-links/personal-links-a.json,interconnect/personal-links/personal-links-b.json|s0035|s0035|s0035|integer[s0035,s0036]|authoritative|s0035
yichen.interconnect/network-settings-and-journal|SYSTEM|system|-||s0043|tuple(journal:integer,settings:integer)|same_contract_only|interconnect-network-a.json,interconnect-network-b.json,interconnect-network-update-journal.json,interconnect-network/{file}|s0043|s0043|s0043|tuple(journal:integer[s0043],settings:integer[s0043])|pending_responsibility|s0043
yichen.interconnect/pending-intents|IDENTITY|person|-||s0044|tuple(group:integer,intent:integer)|same_contract_only|personal-conversation-intents/{binding}/pending-a.json,personal-conversation-intents/{binding}/pending-b.json,personal-conversation-remote-intents/{binding}/pending-a.json,personal-conversation-remote-intents/{binding}/pending-b.json|s0044|s0044|s0044|tuple(group:integer[s0044],intent:integer[s0044])|pending_responsibility|s0044
yichen.interconnect/personal-tls|IDENTITY|person|-|root:OS_PROTECTED|s0039|integer|same_contract_only|interconnect/personal-tls.json|s0039|s0039|s0039|integer[s0039,s0040]|authoritative|s0039
yichen.interconnect/preferences|IDENTITY|person|-|root:OS_PROTECTED|s0041|integer|same_contract_only|interconnect/personal-beichen-a.json,interconnect/personal-beichen-b.json,interconnect/personal-hosting-a.json,interconnect/personal-hosting-b.json,interconnect/personal-name-a.json,interconnect/personal-name-b.json|s0041|s0041|s0041|integer[s0041,s0042]|authoritative|s0041
yichen.interconnect/server-preferences|DATA|data_root|-|root:OS_PROTECTED|s0041|integer|same_contract_only|servers/primary/listener-capacity-a.json,servers/primary/listener-capacity-b.json,servers/primary/listener-preference-a.json,servers/primary/listener-preference-b.json|s0041|s0041|s0041|integer[s0041,s0042]|authoritative|s0041
yichen.interconnect/trust|IDENTITY|person|-|root:OS_PROTECTED|s0033|integer|same_contract_only|interconnect/personal-trust/personal-trust-a.json,interconnect/personal-trust/personal-trust-b.json|s0033|s0033|s0033|integer[s0033,s0034]|authoritative|s0033
yichen.llm_workbench/admission|WORKBENCH|identity_sidecar|-||s0101|tuple(admission:literal,auxiliary:literal)|same_contract_only|b04/admission/{file}|s0101|s0101|s0101|tuple(admission:literal[s0101,s0102],auxiliary:literal[s0101])|pending_responsibility|s0101
yichen.llm_workbench/business-history|WORKBENCH|identity_sidecar|-|leaf:beichen.sequence/managed-mcp-operations,leaf:yichen.llm_workbench/legacy-final-ledger|s0497,s0498,s0499,s0500,s0502,s0505,s0506|integer|same_contract_only|v2_kernel/business-history/{hash}.jsonl|s0502,s0506,s0545,s0546,s0550,s0551,s0552|s0502,s0505|s0356,s0502,s0503,s0505|integer[s0674]|pending_responsibility|s0502,s0503,s0504,s0676
yichen.llm_workbench/business-history-tool-images|WORKBENCH|identity_sidecar|-|leaf:yichen.llm_workbench/business-history|s0502,s0669|integer|same_contract_only|v2_kernel/business-history/{hash}.tool-images.v2.jsonl|s0502,s0546|s0502,s0669|s0502,s0669|integer[s0668]|pending_responsibility|s0502,s0504,s0669,s0676
yichen.llm_workbench/child-model-notes|WORKBENCH|identity_sidecar|-||s0560,s0563|literal|same_contract_only|v2_control/child_model_notes.json|s0560,s0563|s0560,s0563|s0560,s0563|literal[s0561]|authoritative|s0377,s0560
yichen.llm_workbench/control-settings|WORKBENCH|identity_sidecar|-||s0108,s0398|literal|same_contract_only|v2_control/settings.json|s0108|s0108|s0108|literal[s0108]|pending_responsibility|s0108,s0404
yichen.llm_workbench/credentials-bootstrap|WORKBENCH|identity_sidecar|-||s0356|opaque_bytes|same_contract_only|v2_control/legacy_catalog_bootstrap.json,v2_control/secrets.json||s0356|s0356|opaque_bytes|historical_readonly|s0356
yichen.llm_workbench/current-artifacts|WORKBENCH|identity_sidecar|-|leaf:yichen.llm_workbench/business-history|s0507|opaque_bytes|same_contract_only|v2_kernel/current-artifacts/materialized-{id}.bin,v2_kernel/current-artifacts/{owner_sha256}-{hash}.bin|s0507|s0507|s0356,s0503,s0507|opaque_bytes|pending_responsibility|s0503,s0504,s0507,s0676
yichen.llm_workbench/final-continuation-retained-history|WORKBENCH|identity_sidecar|-||s0100,s0116|literal|same_contract_only|b04/{file}|s0100,s0116|s0100,s0116|s0100,s0116|literal[s0100]|pending_responsibility|s0100,s0116
yichen.llm_workbench/identity-allocation|WORKBENCH|identity_sidecar|-||s0118,s0119|unversioned_codec|same_contract_only|b04/{file}|s0118,s0119|s0118,s0119|s0118,s0119|unversioned_codec|pending_responsibility|s0118,s0119
yichen.llm_workbench/leases|WORKBENCH|identity_sidecar|-||s0103|literal|same_contract_only|b04/leases/{file}|s0103|s0103|s0103|literal[s0103,s0104]|pending_responsibility|s0103
yichen.llm_workbench/ledger-head-checkpoints|WORKBENCH|identity_sidecar|-||s0097,s0113,s0114,s0115|literal|same_contract_only|store/{file}|s0097,s0113,s0114,s0115|s0097,s0113,s0114,s0115|s0097,s0113,s0114,s0115|literal[s0097,s0098]|pending_responsibility|s0097,s0113,s0114,s0115
yichen.llm_workbench/legacy-final-ledger|WORKBENCH|identity_sidecar|-||s0107,s0505,s0510,s0516|tuple(final_record:literal,report_receipt:literal)|same_contract_only|v2_kernel/final_ledger/receipts/{hash}/terminal_report/receipt.json,v2_kernel/final_ledger/{hash}.json||s0107,s0505,s0510,s0516|s0356,s0505,s0516|tuple(final_record:literal[s0508],report_receipt:literal[s0509])|historical_readonly|s0504,s0505,s0676
yichen.llm_workbench/lifecycle|WORKBENCH|identity_sidecar|-||s0105|tuple(auxiliary:literal,lifecycle:literal)|same_contract_only|b04/{file}|s0105|s0105|s0105|tuple(auxiliary:literal[s0105],lifecycle:literal[s0105,s0106])|pending_responsibility|s0105
yichen.llm_workbench/management-catalog|WORKBENCH|identity_sidecar|-||s0111|literal|same_contract_only|v2_control/managed_assets/skills/sha256/{hash}.md,v2_control/managed_catalog.json|s0111,s0517|s0111,s0501|s0111,s0501|literal[s0111,s0112]|pending_responsibility|s0111
yichen.llm_workbench/provider-channels|WORKBENCH|identity_sidecar|-||s0356|opaque_bytes|same_contract_only|config/channels.json,v2_control/channels.json||s0356|s0356|opaque_bytes|historical_readonly|s0356
yichen.llm_workbench/scheduler|WORKBENCH|identity_sidecar|-||s0117|unversioned_codec|same_contract_only|b04/{file}|s0117|s0117|s0117|unversioned_codec|pending_responsibility|s0117
yichen.llm_workbench/terminal-reports|WORKBENCH|identity_sidecar|-||s0107|tuple(receipt:literal,report:literal)|same_contract_only|b04/{file}|s0107|s0107|s0107|tuple(receipt:literal[s0107],report:literal[s0107])|pending_responsibility|s0107
yichen.llm_workbench/transactions|WORKBENCH|identity_sidecar|-||s0097,s0113|literal|same_contract_only|store/{file}|s0097,s0113|s0097,s0113|s0097,s0113|literal[s0097,s0099]|pending_responsibility|s0097,s0113
yichen.llm_workbench/web-management|WORKBENCH|identity_sidecar|-||s0356|opaque_bytes|same_contract_only|config/search.json,v2_control/search.json,v2_control/web_management.json||s0356|s0356|opaque_bytes|historical_readonly|s0356
yichen.llm_workbench.assets/descriptors|WORKBENCH|identity_sidecar|-||s0122|integer|same_contract_only|assets/{file}|s0122|s0122|s0122|integer[s0122,s0123]|pending_responsibility|s0122
yichen.llm_workbench.assets/host-descriptors|SYSTEM|system|-||s0122|integer|same_contract_only|workbench-assets/{file}|s0122|s0122|s0122|integer[s0122,s0123]|pending_responsibility|s0122
yichen.llmcore/configuration-and-recovery|BEICHEN|identity_sidecar|-|root:OS_PROTECTED|s0120,s0121|literal|same_contract_only|{file}|s0120,s0121|s0120,s0121|s0120,s0121|literal[s0120]|authoritative|s0120,s0121
yichen.localfiles/local-save-recovery|DATA|person|-|leaf:yichen.identity/profile|s0741|tuple(control:integer,payload:opaque_bytes)|same_contract_only|local-save-recovery-v1/{hash}/admission,local-save-recovery-v1/{hash}/slot-{id}-backup.bin,local-save-recovery-v1/{hash}/slot-{id}-intent.json,local-save-recovery-v1/{hash}/slot-{id}-ready.json,local-save-recovery-v1/{hash}/slot-{id}-stage.bin,local-save-recovery-v1/{hash}/slot-{id}-terminal.json|s0741|s0741|s0741|tuple(control:integer[s0741],payload:opaque_bytes)|pending_responsibility|s0741
yichen.localfiles/pending-local-file-refs|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0202|unversioned_codec|same_contract_only|localStorage/yichen.local-files.pending-references.v1|s0202|s0202|s0202|unversioned_codec|pending_responsibility|s0202
yichen.maintenance/auth-refresh|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0312,s0314|integer|same_contract_only|auth-refresh.json|s0312,s0314|s0312,s0314|s0312,s0314|integer[s0312]|pending_responsibility|s0309,s0315
yichen.maintenance/check-cache|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310,s0314,s0330,s0607,s0608|tuple(record:integer,report:unversioned_codec)|same_contract_only|dependency-check.json,dependency-check.next.json|s0310,s0314,s0330|s0310,s0314,s0330|s0310,s0314|tuple(record:integer[s0310],report:unversioned_codec)|derived_with_authority|s0309,s0315
yichen.maintenance/check-cache-staging|MANAGED_INSTALLATION|installation|check-cache|leaf:yichen.maintenance/ownership|s0310|opaque_bytes|same_contract_only|dependency-check.staging.json|s0310|s0310|s0310|opaque_bytes|derived_with_authority|s0309,s0310,s0315
yichen.maintenance/control-staging|DATA|installation|-|leaf:yichen.runtime/maintenance-pending|s0209,s0340,s0342,s0348|tuple(control:integer,fragment:opaque_bytes)|same_contract_only|maintenance-control-staging/{hash}.next.json|s0342,s0348|s0342|s0342|tuple(control:integer[s0209],fragment:opaque_bytes)|pending_responsibility|s0342
yichen.maintenance/dependency-state|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310,s0314|tuple(family:integer,snapshot:unversioned_codec)|same_contract_only|deps/cpu.json,deps/cpu.next.json,deps/shared-gpu.json,deps/shared-gpu.next.json|s0310,s0314|s0310,s0314|s0310,s0314|tuple(family:integer[s0310],snapshot:unversioned_codec)|pending_responsibility|s0309,s0315
yichen.maintenance/dependency-state-staging|MANAGED_INSTALLATION|installation|dependency-state|leaf:yichen.maintenance/ownership|s0310|opaque_bytes|same_contract_only|deps/cpu.staging.json,deps/shared-gpu.staging.json|s0310|s0310|s0310|opaque_bytes|derived_with_authority|s0309,s0310,s0315
yichen.maintenance/download-cache|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0311|opaque_bytes|same_contract_only|cache/{hash}/{filename}|s0311|s0311|s0311|opaque_bytes|derived_with_authority|s0309,s0315
yichen.maintenance/download-partials|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0311|opaque_bytes|same_contract_only|cache/{hash}/{filename}.{id}.part|s0311|s0311|s0311|opaque_bytes|pending_responsibility|s0309,s0315
yichen.maintenance/environment-receipts|MANAGED_INSTALLATION|installation|environments|leaf:yichen.maintenance/ownership|s0310,s0314|unversioned_codec|same_contract_only|deps/env/{id}/ready.json|s0310,s0314|s0310,s0314,s0316|s0310,s0314,s0316|unversioned_codec|pending_responsibility|s0309,s0315
yichen.maintenance/environments|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310,s0317,s0325,s0329|opaque_bytes|same_contract_only|deps/env/{id}/{file},deps/py/{id}/{file},deps/work/{id}/{file}|s0310,s0317,s0325,s0329|s0310,s0316,s0317,s0325,s0329|s0310,s0316,s0317|opaque_bytes|opaque_authority|s0309,s0315
yichen.maintenance/github-token|OS_PROTECTED|os_user|-|leaf:yichen.maintenance/ownership|s0312|unversioned_codec|same_contract_only|yichen.update.{binding}.{id}|s0312|s0312|s0312|unversioned_codec|authoritative|s0008,s0309,s0312,s0315
yichen.maintenance/locks|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0309|opaque_bytes|same_contract_only|locks/{file}|s0309|s0309|s0309|opaque_bytes|pending_responsibility|s0309,s0315
yichen.maintenance/ownership|MANAGED_INSTALLATION|installation|-||s0309,s0314|integer|same_contract_only|owner.json|s0309,s0314|s0309,s0314,s0316|s0309,s0314,s0316|integer[s0309]|authoritative|s0309,s0315
yichen.maintenance/probe-scratch|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0310|opaque_bytes|same_contract_only|deps/probe/{file}|s0310|s0310|s0309,s0315|opaque_bytes|derived_with_authority|s0309,s0310,s0315
yichen.maintenance/python-index|MANAGED_INSTALLATION|installation|environments|leaf:yichen.maintenance/ownership|s0310,s0314|unversioned_codec|same_contract_only|deps/py/index/{hash}.json,deps/py/index/{hash}.next.json|s0310,s0314|s0310,s0314,s0316|s0310,s0314,s0316|unversioned_codec|pending_responsibility|s0309,s0315
yichen.maintenance/update-network-policy|DATA|installation|-|leaf:yichen.maintenance/ownership|s0315,s0740|integer|same_contract_only|update-network-v1.json,update-network-v1.staging/{hash}.next.json|s0740|s0740|s0740|integer[s0740]|authoritative|s0740
yichen.maintenance/update-prepared|MANAGED_INSTALLATION|installation|update-staging|leaf:yichen.maintenance/ownership|s0313,s0314,s0342|integer|same_contract_only|update/u-{id}/prepared.json|s0313,s0314|s0313,s0314,s0342|s0313,s0314,s0342|integer[s0313]|pending_responsibility|s0309,s0315
yichen.maintenance/update-staging|MANAGED_INSTALLATION|installation|-|leaf:yichen.maintenance/ownership|s0313,s0317,s0325|opaque_bytes|same_contract_only|update/u-{id}/{file}|s0313,s0317,s0325|s0313,s0317,s0325|s0313,s0317,s0325|opaque_bytes|pending_responsibility|s0309,s0315
yichen.models/avatar-library|APP_LOCAL|app_local|-||s0006,s0192|external_format|same_contract_only|{file}|s0006,s0192|s0006,s0192|s0006,s0192|external_format|opaque_authority|s0006,s0192
yichen.models/sovits-deps|BEICHEN|identity_sidecar|sovits-voice||s0318,s0319|integer|same_contract_only|models/gpt-sovits-minimal/.deps-{id}.tmp,models/gpt-sovits-minimal/.deps.json|s0318|s0318|s0318|integer[s0319]|authoritative|s0189,s0318
yichen.models/sovits-voice|BEICHEN|identity_sidecar|-||s0189,s0191|tuple(voice:integer,weights_reference_audio:opaque_bytes)|same_contract_only|models/gpt-sovits-minimal/{file}|s0189,s0191|s0189,s0191|s0189,s0191|tuple(voice:integer[s0189,s0190],weights_reference_audio:opaque_bytes)|opaque_authority|s0189,s0191
yichen.modstore/owned-archive-evidence|DATA|data_root|-||s0415,s0416|tuple(archive_bytes:opaque_bytes,binding:unversioned_codec,delivery:unversioned_codec,import_identity:unversioned_codec,review:unversioned_codec)|same_contract_only|postgres/{file}|s0415|s0415|s0415|tuple(archive_bytes:opaque_bytes,binding:unversioned_codec,delivery:unversioned_codec,import_identity:unversioned_codec,review:unversioned_codec)|pending_responsibility|s0414,s0415,s0417
yichen.modstore/repositories|DATA|data_root|-||s0488|unversioned_codec|same_contract_only|postgres/{file}|s0488,s0489|s0488|s0488|unversioned_codec|authoritative|s0414,s0489
yichen.multimedia/playlists-and-resource-refs|IDENTITY|person|-||s0148,s0150|integer|same_contract_only|modules/multimedia/playlists-a.json,modules/multimedia/playlists-b.json|s0148,s0150|s0148,s0150|s0148,s0150|integer[s0148,s0149]|authoritative|s0148,s0150
yichen.notebook/body-codecs|IDENTITY|workspace|document||s0144,s0145|tuple(canvas:integer,elements_assets_extensions_notes:unversioned_codec,page_unit:integer)|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0144,s0145|s0144,s0145|s0144,s0145|tuple(canvas:integer[s0144],elements_assets_extensions_notes:unversioned_codec,page_unit:integer[s0144])|authoritative|s0144,s0145
yichen.notebook/checkpoint|IDENTITY|workspace|sqlite|leaf:yichen.notebook/office-record|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0743|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0743|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0743|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0743|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
yichen.notebook/document|IDENTITY|workspace|sqlite||s0141,s0143,s0144,s0145,s0215,s0743|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215,s0743|s0141,s0143,s0144,s0145,s0215,s0743|s0141,s0143,s0144,s0145,s0215,s0743|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
yichen.notebook/native-portable|USER_ORIGINALS|portable|-||s0144,s0145,s0146|tuple(document_version:integer,format:literal,opaque_extensions:unversioned_codec,version:integer)|same_contract_only|{filename}|s0144,s0145,s0146|s0144,s0145,s0146|s0144,s0145,s0146|tuple(document_version:integer[s0144],format:literal[s0144],opaque_extensions:unversioned_codec,version:integer[s0144])|authoritative|s0144,s0145,s0146
yichen.notebook/office-body-codecs|IDENTITY|workspace|office-record||s0236,s0237,s0238,s0239|tuple(assets:unversioned_codec,deck:tuple(engine_id:literal,engine_version:literal,model:unversioned_codec,snapshot_version:integer),format:literal,format_version:integer,workbook:tuple(engine_id:literal,engine_version:literal,model:unversioned_codec,snapshot_version:integer))|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0236,s0237,s0238,s0239|s0236,s0237,s0238,s0239|s0236,s0237,s0238,s0239|tuple(assets:unversioned_codec,deck:tuple(engine_id:literal[s0236,s0237,s0238],engine_version:literal[s0236,s0237,s0238],model:unversioned_codec,snapshot_version:integer[s0236,s0237,s0238]),format:literal[s0236,s0237,s0238],format_version:integer[s0236,s0237,s0238],workbook:tuple(engine_id:literal[s0236,s0237,s0238],engine_version:literal[s0236,s0237,s0238],model:unversioned_codec,snapshot_version:integer[s0236,s0237,s0238]))|authoritative|s0141
yichen.notebook/office-native-portable|USER_ORIGINALS|portable|-|leaf:yichen.notebook/office-body-codecs|s0237,s0238,s0239|tuple(format:literal,format_version:integer)|same_contract_only|{filename}|s0237,s0238,s0239|s0237,s0238,s0239|s0237,s0238,s0239|tuple(format:literal[s0237,s0238],format_version:integer[s0237,s0238])|authoritative|s0238
yichen.notebook/office-record|IDENTITY|workspace|sqlite||s0141,s0215,s0236,s0240,s0241|integer|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0215,s0236,s0240,s0241|s0141,s0215,s0236,s0240,s0241|s0141,s0215,s0236,s0240,s0241|integer[s0215,s0236,s0240]|authoritative|s0141
yichen.notebook/office-recovery-intent|IDENTITY|workspace|checkpoint|leaf:yichen.notebook/office-record|s0141,s0215,s0240,s0241|integer|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0215,s0240,s0241|s0141,s0215,s0240,s0241|s0141,s0215,s0240,s0241|integer[s0141,s0215,s0241]|authoritative|s0141
yichen.notebook/operation-result|IDENTITY|workspace|sqlite|leaf:yichen.notebook/office-record|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0742,s0743|tuple(chunk_manifest:integer,inline_json:unversioned_codec)|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0742,s0743|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0742,s0743|s0141,s0143,s0144,s0145,s0215,s0240,s0241,s0742,s0743|tuple(chunk_manifest:integer[s0742],inline_json:unversioned_codec)|authoritative|s0141,s0143,s0144,s0145
yichen.notebook/pre-v3|IDENTITY|workspace|-|leaf:yichen.notebook/sqlite|s0141,s0743,s0744,s0745,s0746|tuple(owner:integer,staging:opaque_bytes)|same_contract_only|modules/notebook/{workspace}/pre-v3/notebook.sqlite3,modules/notebook/{workspace}/pre-v3/notebook.sqlite3-journal,modules/notebook/{workspace}/pre-v3/notebook.sqlite3-shm,modules/notebook/{workspace}/pre-v3/notebook.sqlite3-wal,modules/notebook/{workspace}/pre-v3/staged-{id}.sqlite3,modules/notebook/{workspace}/pre-v3/staged-{id}.sqlite3-journal,modules/notebook/{workspace}/pre-v3/staged-{id}.sqlite3-shm,modules/notebook/{workspace}/pre-v3/staged-{id}.sqlite3-wal|s0141,s0743,s0744,s0745,s0746|s0141,s0743,s0744,s0745,s0746|s0141,s0743,s0744,s0745,s0746|tuple(owner:integer[s0743],staging:opaque_bytes)|authoritative|s0141,s0743,s0744
yichen.notebook/source-session|USER_ORIGINALS|portable|-|leaf:yichen.notebook/native-portable,leaf:yichen.notebook/office-native-portable|s0147,s0238,s0240,s0242|external_format|same_contract_only|{filename}|s0147,s0238,s0240,s0242|s0147,s0238,s0240,s0242|s0147,s0238,s0240,s0242|external_format|authoritative|s0147
yichen.notebook/sqlite|IDENTITY|workspace|-||s0141,s0215,s0742,s0743,s0744,s0745|integer|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0215,s0742,s0743,s0744,s0745|s0141,s0215,s0742,s0743,s0744,s0745|s0141,s0215,s0742,s0743,s0744,s0745|integer[s0141,s0142,s0743]|authoritative|s0141
yichen.notebook/template|IDENTITY|workspace|sqlite||s0141,s0143,s0144,s0145,s0215,s0743|unversioned_codec|same_contract_only|modules/notebook/{workspace}/notebook.sqlite3|s0141,s0143,s0144,s0145,s0215,s0743|s0141,s0143,s0144,s0145,s0215,s0743|s0141,s0143,s0144,s0145,s0215,s0743|unversioned_codec|authoritative|s0141,s0143,s0144,s0145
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
yichen.resource/database-collections|WORKSPACE|workspace|-|leaf:yichen.resource/database-job-store|s0647|unversioned_codec|same_contract_only|database-index/collections.sqlite3,database-index/collections.sqlite3-journal|s0647|s0647|s0647|unversioned_codec|authoritative|s0002,s0645,s0649
yichen.resource/database-document-ocr|WORKSPACE|workspace|database-in-flight|leaf:yichen.llm_workbench/business-history,leaf:yichen.llm_workbench/business-history-tool-images,leaf:yichen.resource/database-in-flight|s0652,s0666,s0734|unversioned_codec|same_contract_only|database-index/work/{hash}/pdf/{hash}/material/ocr-document/active.json,database-index/work/{hash}/pdf/{hash}/material/ocr-document/database_ocr_{id}/page-{id}.json,database-index/work/{hash}/pdf/{hash}/material/ocr-document/database_ocr_{id}/receipt.json,database-index/work/{hash}/pdf/{hash}/material/ocr-document/verified-{id}.json|s0666,s0734|s0652,s0734|s0652,s0734|unversioned_codec|pending_responsibility|s0002,s0645,s0646,s0649,s0652,s0734,s0735,s0736,s0737
yichen.resource/database-in-flight|WORKSPACE|workspace|database-job-store|leaf:yichen.resource/database-job-store,leaf:yichen.resource/portable-ycr|s0646,s0650,s0651,s0652,s0653,s0654,s0655,s0656,s0657,s0666,s0734,s0737|unversioned_codec|same_contract_only|database-index/handoff/database_slice_{id}.json,database-index/incoming,database-index/learning-material/{hash}/{binding}/{hash},database-index/work/{hash}/{binding}/{hash}/material,database-index/work/{hash}/{binding}/{hash}/slices/{id}|s0646,s0650,s0651,s0652,s0653,s0654,s0655,s0657,s0666,s0734|s0646,s0650,s0651,s0652,s0653,s0654,s0655,s0656,s0657,s0666,s0734,s0735,s0736,s0737|s0646,s0650,s0651,s0652,s0653,s0654,s0655,s0656,s0657,s0666,s0734,s0735,s0736,s0737|unversioned_codec|pending_responsibility|s0002,s0645,s0646,s0649,s0650,s0653,s0657
yichen.resource/database-job-store|WORKSPACE|workspace|-|leaf:yichen.resource/portable-ycr|s0646,s0650|unversioned_codec|same_contract_only|database-index/index.sqlite3,database-index/index.sqlite3-journal|s0646,s0650|s0646,s0650|s0646,s0650|unversioned_codec|pending_responsibility|s0002,s0645,s0649
yichen.resource/database-published-artifacts|USER_ORIGINALS|portable|portable-ycr|leaf:yichen.resource/portable-ycr|s0656,s0662,s0665|tuple(database:integer,resource_copy:opaque_bytes,ycr_section:integer)|same_contract_only|易辰数据/数据库/item-{hash}-{hash}-{hash}.json,易辰数据/资源副本/item-{hash}-{hash}-{hash}.md|s0656,s0662|s0656,s0662,s0665|s0656,s0662,s0665|tuple(database:integer[s0663],resource_copy:opaque_bytes,ycr_section:integer[s0664])|authoritative|s0007,s0656,s0662
yichen.resource/database-published-images|USER_ORIGINALS|portable|database-published-artifacts|leaf:yichen.resource/database-published-artifacts|s0656|opaque_bytes|same_contract_only|易辰数据/资源副本/assets/{filename}|s0656|s0656|s0656|opaque_bytes|opaque_authority|s0656,s0662
yichen.resource/database-readback-transfer|WORKSPACE|workspace|-|leaf:yichen.resource/database-published-artifacts|s0646,s0655,s0656|unversioned_codec|same_contract_only|database-index/readback/{hash}.json|s0656|s0646,s0655|s0646,s0655|unversioned_codec|derived_with_authority|s0002,s0645,s0649,s0656
yichen.resource/database-settings|WORKSPACE|workspace|-||s0648,s0655|unversioned_codec|same_contract_only|database-index/database-index-settings.json|s0648,s0649,s0655|s0646,s0648,s0649|s0646,s0648,s0649|unversioned_codec|authoritative|s0002,s0645,s0649
yichen.resource/index-scheme|SYSTEM|system|-||s0166,s0167,s0168,s0169|integer|same_contract_only|resource-manager/index-schemes/{storage_key}.json|s0166,s0167,s0168,s0169|s0166,s0167,s0168,s0169|s0166,s0167,s0168,s0169|integer[s0166]|authoritative|s0166,s0167,s0168,s0169
yichen.resource/invalid-credential-resolution|USER_ORIGINALS|portable|-|leaf:yichen.resource/staged-and-review-jsonb|s0164,s0178|unversioned_codec|same_contract_only|{filename}|s0164,s0178|s0164,s0178|s0164,s0178|unversioned_codec|pending_responsibility|s0164,s0178
yichen.resource/managed-imports-and-credentials|SYSTEM|system|-|leaf:yichen.resource/portable-ycr|s0167|opaque_bytes|same_contract_only|resource-manager/credentials/{storage_key}/{file},resource-manager/imports/{storage_key}/{file}|s0167|s0167|s0167|opaque_bytes|opaque_authority|s0167
yichen.resource/ocr-checkpoint|USER_ORIGINALS|portable|-||s0177|integer|same_contract_only|.ocr-work/{id}/journal.json,.ocr-work/{id}/pages/{file}|s0177|s0177|s0177|integer[s0177]|pending_responsibility|s0177
yichen.resource/portable-ycr|USER_ORIGINALS|portable|-||s0007,s0166,s0175,s0176|tuple(credential:integer,index_document:integer,information_package:integer,manifest:integer,user_metadata:integer)|same_contract_only|{filename}|s0007,s0166,s0175,s0176|s0007,s0166,s0175,s0176|s0007,s0166,s0175,s0176|tuple(credential:integer[s0175],index_document:integer[s0166],information_package:integer[s0176],manifest:integer[s0007],user_metadata:integer[s0007])|authoritative|s0007,s0166,s0175,s0176
yichen.resource/resource-review-drafts|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0196,s0203|integer|same_contract_only|localStorage/resource-review/{id}|s0196,s0203|s0196,s0203|s0196,s0203|integer[s0196]|pending_responsibility|s0196,s0203
yichen.resource/stage3-classification-and-jobs|SYSTEM|system|-||s0170,s0171,s0172|unversioned_codec|same_contract_only|resource-manager/stage3-classification-owners/{owner}/design-jobs/{file},resource-manager/stage3-classification-owners/{owner}/stage3-slice-classifications/{id}.stage3-slice.json|s0170,s0171,s0172|s0170,s0171,s0172|s0170,s0171,s0172|unversioned_codec|pending_responsibility|s0170,s0171,s0172
yichen.resource/stage3-materials|SYSTEM|system|-||s0167|opaque_bytes|same_contract_only|resource-manager/stage3/artifacts/{file},resource-manager/stage3/material-input/{file},resource-manager/stage3/ocr-input/{file}|s0167|s0167|s0167|opaque_bytes|pending_responsibility|s0167
yichen.resource/staged-and-review-jsonb|DATA|data_root|-||s0164,s0165,s0218,s0677|tuple(fact_review_unit:integer,staged_envelope:integer)|same_contract_only|postgres/{file}|s0164,s0165,s0218,s0555,s0556,s0677|s0164,s0165,s0218,s0555,s0556,s0677|s0164,s0165,s0218,s0555,s0556,s0677|tuple(fact_review_unit:integer[s0165],staged_envelope:integer[s0218])|pending_responsibility|s0164,s0165
yichen.resource.externalcollection/cover-originals|IDENTITY|person|-||s0188|opaque_bytes|same_contract_only|external-resource-covers/{provider}/{filename}|s0188|s0188|s0188|opaque_bytes|opaque_authority|s0188
yichen.resource.externalcollection/credential-bilibili|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0183|unversioned_codec|same_contract_only|external.bilibili.v1.{owner_sha256}|s0179,s0183|s0179,s0183|s0179,s0183|unversioned_codec|authoritative|s0179,s0183
yichen.resource.externalcollection/credential-kugou|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0182|unversioned_codec|same_contract_only|external.kugou.v1.{owner_sha256}|s0179,s0182|s0179,s0182|s0179,s0182|unversioned_codec|authoritative|s0179,s0182
yichen.resource.externalcollection/credential-netease|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0180|unversioned_codec|same_contract_only|external.netease.v1.{owner_sha256}|s0179,s0180|s0179,s0180|s0179,s0180|unversioned_codec|authoritative|s0179,s0180
yichen.resource.externalcollection/credential-qq|OS_PROTECTED|os_user|-|leaf:yichen.identity/profile|s0179,s0181|unversioned_codec|same_contract_only|external.qq.v1.{owner_sha256}|s0179,s0181|s0179,s0181|s0179,s0181|unversioned_codec|authoritative|s0179,s0181
yichen.resource_save/ordinary-files|RESOURCE_DATA|person|-||s0004|opaque_bytes|same_contract_only|{filename}|s0004|s0004|s0004|opaque_bytes|opaque_authority|s0004
yichen.runtime/active-release|INSTALLATION|installation|-||s0206,s0327,s0342,s0348,s0747|integer|same_contract_only|active-release.json,active-release.next.json|s0206,s0327,s0342,s0348|s0206,s0342,s0346,s0348,s0747|s0206,s0342,s0346,s0348,s0747|integer[s0206]|pending_responsibility|s0206
yichen.runtime/builtin-model-assets|INSTALLATION|installation|-|leaf:yichen.runtime/release-manifest|s0189,s0247,s0317,s0330,s0343,s0346,s0347,s0567,s0568,s0569,s0571,s0572,s0576,s0577,s0578,s0579,s0580,s0581,s0582,s0583,s0584,s0587|tuple(catalog:integer,model_bytes:opaque_bytes,sources:integer)|same_contract_only|.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sensevoice-zh-int8/model.int8.onnx,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sensevoice-zh-int8/tokens.txt,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/bert/config.json,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/bert/pytorch_model.bin,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/bert/tokenizer.json,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/MONOPHONIC_CHARS.txt,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/POLYPHONIC_CHARS.txt,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/bopomofo_to_pinyin_wo_tune_dict.json,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/char_bopomofo_dict.json,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/g2pW.onnx,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/hubert/config.json,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/hubert/preprocessor_config.json,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/hubert/pytorch_model.bin,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/language/lid.176.bin,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/sv/pretrained_eres2netv2w24s4ep4.ckpt,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/official-base/GPT.ckpt,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/official-base/SoVITS.pth,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/date.fst,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/lexicon.txt,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/model.int8.onnx,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/number.fst,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/phone.fst,.r/{id}/runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/tokens.txt,.r/{id}/runtime/maintenance/builtin-model-assets.json,.r/{id}/runtime/maintenance/builtin-model-sources.json,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/det/config.json,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/det/inference.json,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/det/inference.pdiparams,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/det/inference.yml,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/rec/config.json,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.json,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.pdiparams,.r/{id}/runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.yml,.r/{id}/runtime/model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf,model-assets/models/ocr/pp-ocrv5/det/config.json,model-assets/models/ocr/pp-ocrv5/det/inference.json,model-assets/models/ocr/pp-ocrv5/det/inference.pdiparams,model-assets/models/ocr/pp-ocrv5/det/inference.yml,model-assets/models/ocr/pp-ocrv5/rec/config.json,model-assets/models/ocr/pp-ocrv5/rec/inference.json,model-assets/models/ocr/pp-ocrv5/rec/inference.pdiparams,model-assets/models/ocr/pp-ocrv5/rec/inference.yml,model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf,model-assets/models/sensevoice-zh-int8/model.int8.onnx,model-assets/models/sensevoice-zh-int8/tokens.txt,model-assets/models/sovits-native/common/bert/config.json,model-assets/models/sovits-native/common/bert/pytorch_model.bin,model-assets/models/sovits-native/common/bert/tokenizer.json,model-assets/models/sovits-native/common/g2pw/MONOPHONIC_CHARS.txt,model-assets/models/sovits-native/common/g2pw/POLYPHONIC_CHARS.txt,model-assets/models/sovits-native/common/g2pw/bopomofo_to_pinyin_wo_tune_dict.json,model-assets/models/sovits-native/common/g2pw/char_bopomofo_dict.json,model-assets/models/sovits-native/common/g2pw/g2pW.onnx,model-assets/models/sovits-native/common/hubert/config.json,model-assets/models/sovits-native/common/hubert/preprocessor_config.json,model-assets/models/sovits-native/common/hubert/pytorch_model.bin,model-assets/models/sovits-native/common/language/lid.176.bin,model-assets/models/sovits-native/common/sv/pretrained_eres2netv2w24s4ep4.ckpt,model-assets/models/sovits-native/official-base/GPT.ckpt,model-assets/models/sovits-native/official-base/SoVITS.pth,model-assets/models/vits-aishell3-zh-int8/date.fst,model-assets/models/vits-aishell3-zh-int8/lexicon.txt,model-assets/models/vits-aishell3-zh-int8/model.int8.onnx,model-assets/models/vits-aishell3-zh-int8/number.fst,model-assets/models/vits-aishell3-zh-int8/phone.fst,model-assets/models/vits-aishell3-zh-int8/tokens.txt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sensevoice-zh-int8/model.int8.onnx,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sensevoice-zh-int8/tokens.txt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/bert/config.json,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/bert/pytorch_model.bin,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/bert/tokenizer.json,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/MONOPHONIC_CHARS.txt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/POLYPHONIC_CHARS.txt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/bopomofo_to_pinyin_wo_tune_dict.json,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/char_bopomofo_dict.json,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/g2pw/g2pW.onnx,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/hubert/config.json,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/hubert/preprocessor_config.json,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/hubert/pytorch_model.bin,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/language/lid.176.bin,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/common/sv/pretrained_eres2netv2w24s4ep4.ckpt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/official-base/GPT.ckpt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native/official-base/SoVITS.pth,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/date.fst,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/lexicon.txt,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/model.int8.onnx,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/number.fst,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/phone.fst,runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/vits-aishell3-zh-int8/tokens.txt,runtime/maintenance/builtin-model-assets.json,runtime/maintenance/builtin-model-sources.json,runtime/model-assets/models/ocr/pp-ocrv5/det/config.json,runtime/model-assets/models/ocr/pp-ocrv5/det/inference.json,runtime/model-assets/models/ocr/pp-ocrv5/det/inference.pdiparams,runtime/model-assets/models/ocr/pp-ocrv5/det/inference.yml,runtime/model-assets/models/ocr/pp-ocrv5/rec/config.json,runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.json,runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.pdiparams,runtime/model-assets/models/ocr/pp-ocrv5/rec/inference.yml,runtime/model-assets/models/qwen3.5-0.8b-q8_0/Qwen3.5-0.8B-Q8_0.gguf|s0317,s0328,s0344,s0346,s0347,s0348,s0568,s0581,s0587|s0189,s0247,s0310,s0317,s0330,s0343,s0346,s0347,s0567,s0568,s0569,s0571,s0572,s0573,s0574,s0575,s0576,s0577,s0578,s0579,s0580,s0582,s0583,s0584|s0189,s0247,s0310,s0317,s0330,s0343,s0346,s0347,s0567,s0568,s0569,s0571,s0572,s0573,s0574,s0575,s0576,s0577,s0578,s0579,s0580,s0582,s0583,s0584|tuple(catalog:integer[s0567],model_bytes:opaque_bytes,sources:integer[s0569])|opaque_authority|s0189,s0317,s0320,s0328,s0330,s0348,s0567,s0568,s0569,s0572,s0573,s0574,s0575,s0576,s0579,s0584
yichen.runtime/builtin-model-copy-stage|INSTALLATION_PARENT|installation|-|leaf:yichen.runtime/builtin-model-assets|s0568|opaque_bytes|same_contract_only|.yb-stage-{id}/publish|s0568|s0568|s0568|opaque_bytes|pending_responsibility|s0568
yichen.runtime/data-root-descriptor|INSTALLATION|installation|-||s0003|integer|same_contract_only|yichen-data-root.json|s0003|s0003|s0003|integer[s0003]|authoritative|s0003
yichen.runtime/installer-backup|INSTALLATION|installation|-||s0321,s0322,s0323,s0324,s0326,s0327,s0334,s0335,s0337,s0338,s0339,s0342,s0348,s0351,s0352,s0353,s0354,s0355,s0356,s0357,s0568,s0570,s0580,s0746,s0747,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|tuple(builtin_model_move:integer,candidate_manifest:opaque_bytes,certificate:integer,inventory:tuple(legacy:unversioned_codec,scoped_envelope:integer),journal:integer,local_024_binding:integer,owner:integer,p17_recovery:tuple(activation:opaque_bytes,control:integer,inventory:unversioned_codec,stage_proof:unversioned_codec),payload:opaque_bytes,recovery_point:integer,result:integer,retirement:tuple(candidate_identity:integer,intent:integer,payload:opaque_bytes,result:integer))|same_contract_only|.yu/owner.json,.yu/u-{session}/backup-inventory.json,.yu/u-{session}/candidate-manifest.json,.yu/u-{session}/candidate-manifest.next.json,.yu/u-{session}/failed-activation.json,.yu/u-{session}/failed-active-release.json,.yu/u-{session}/failed-next-activation.json,.yu/u-{session}/installer-result.json,.yu/u-{session}/maintenance-journal.interrupted-{id}.json,.yu/u-{session}/maintenance-journal.json,.yu/u-{session}/maintenance-journal.next.json,.yu/u-{session}/maintenance-journal.previous.json,.yu/u-{session}/new-program/{file},.yu/u-{session}/old-data/{file},.yu/u-{session}/old-program/{file},.yu/u-{session}/old-root/active-release.json,.yu/u-{session}/old-root/yichen.exe,.yu/u-{session}/owned-new-program.json,.yu/u-{session}/owned-old-data.json,.yu/u-{session}/owned-old-program.json,.yu/u-{session}/owned-old-root.json,.yu/u-{session}/owned-previous-program.json,.yu/u-{session}/owner.json,.yu/u-{session}/p17-recovery/{file},.yu/u-{session}/retention-candidate.json,.yu/u-{session}/retention-candidate.next.json,.yu/u-{session}/retention-failed-candidate/{file},.yu/u-{session}/retention-intent.json,.yu/u-{session}/retention-intent.next.json,.yu/u-{session}/retention-result.json,.yu/u-{session}/retention-result.next.json,.yu/u-{session}/retiring-slot/{file}|s0321,s0322,s0323,s0324,s0326,s0327,s0334,s0335,s0337,s0338,s0339,s0340,s0342,s0348,s0351,s0352,s0353,s0354,s0355,s0356,s0357,s0365,s0568,s0580,s0746,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|s0321,s0322,s0323,s0324,s0326,s0334,s0335,s0337,s0338,s0342,s0348,s0351,s0352,s0353,s0354,s0355,s0356,s0357,s0568,s0570,s0580,s0633,s0634,s0718,s0746,s0747,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|s0321,s0322,s0323,s0324,s0326,s0334,s0335,s0337,s0338,s0342,s0348,s0351,s0352,s0353,s0354,s0355,s0356,s0357,s0568,s0570,s0580,s0633,s0634,s0718,s0746,s0747,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|tuple(builtin_model_move:integer[s0568],candidate_manifest:opaque_bytes,certificate:integer[s0323],inventory:tuple(legacy:unversioned_codec,scoped_envelope:integer[s0353,s0357]),journal:integer[s0207,s0324,s0335],local_024_binding:integer[s0334,s0342,s0348],owner:integer[s0323],p17_recovery:tuple(activation:opaque_bytes,control:integer[s0334],inventory:unversioned_codec,stage_proof:unversioned_codec),payload:opaque_bytes,recovery_point:integer[s0342],result:integer[s0326],retirement:tuple(candidate_identity:integer[s0342],intent:integer[s0342],payload:opaque_bytes,result:integer[s0342]))|pending_responsibility|s0323,s0324,s0334,s0342,s0348
yichen.runtime/installer-backup-removal|INSTALLATION|installation|installer-backup|leaf:yichen.runtime/active-release,leaf:yichen.runtime/installer-backup,leaf:yichen.runtime/maintenance-pending,leaf:yichen.runtime/release-slots|s0323,s0324,s0342,s0348,s0580,s0746,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|integer|same_contract_only|.yu/u-{session}/manual-backup-removal/completed.json,.yu/u-{session}/manual-backup-removal/intent.json|s0323,s0324,s0342,s0348,s0580,s0746,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|s0323,s0324,s0342,s0348,s0580,s0746,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|s0323,s0324,s0342,s0348,s0580,s0746,s0749,s0750,s0751,s0752,s0753,s0754,s0755,s0756,s0757,s0758,s0759|integer[s0749]|pending_responsibility|s0323,s0749
yichen.runtime/local-024-setup-recovery|INSTALLATION|installation|installer-backup|leaf:yichen.runtime/installer-backup,leaf:yichen.runtime/maintenance-pending|s0334,s0342,s0348,s0746|tuple(activation:opaque_bytes,control:integer,failed_data:opaque_bytes,helper:opaque_bytes,inventory:unversioned_codec,stage_proof:unversioned_codec)|same_contract_only|.yu/u-{session}/local-023-to-024-recovery/failed-active-release.json,.yu/u-{session}/local-023-to-024-recovery/failed-active-release.next.json,.yu/u-{session}/local-023-to-024-recovery/failed-data-inventory.json,.yu/u-{session}/local-023-to-024-recovery/failed-data-inventory.next.json,.yu/u-{session}/local-023-to-024-recovery/failed-data/{file},.yu/u-{session}/local-023-to-024-recovery/preserved.json,.yu/u-{session}/local-023-to-024-recovery/preserved.next.json,.yu/u-{session}/local-023-to-024-recovery/restore-stage.json,.yu/u-{session}/local-023-to-024-recovery/restore-stage.next.json,.yu/u-{session}/local-023-to-024-recovery/restored.json,.yu/u-{session}/local-023-to-024-recovery/restored.next.json,.yu/u-{session}/local-023-to-024-recovery/restoring-data.json,.yu/u-{session}/local-023-to-024-recovery/restoring-data.next.json,.yu/u-{session}/local-023-to-024-recovery/yichen-updater.exe|s0334,s0348,s0719,s0746|s0334,s0342,s0348,s0718,s0719,s0746|s0334,s0342,s0348,s0718,s0719,s0746|tuple(activation:opaque_bytes,control:integer[s0334],failed_data:opaque_bytes,helper:opaque_bytes,inventory:unversioned_codec,stage_proof:unversioned_codec)|pending_responsibility|s0323,s0324,s0334,s0342,s0348
yichen.runtime/local-024-setup-recovery-stage|SYSTEM|system|maintenance-pending|leaf:yichen.runtime/local-024-setup-recovery,leaf:yichen.runtime/maintenance-pending|s0334,s0353|opaque_bytes|same_contract_only|local-023-to-024-stage-{session}/{file}|s0334,s0719|s0334,s0353,s0719|s0334,s0353,s0719|opaque_bytes|pending_responsibility|s0334
yichen.runtime/maintenance-backup-material|MAINTENANCE_BACKUP|portable|-|leaf:yichen.runtime/maintenance-journal|s0321,s0322,s0324,s0334,s0335,s0337,s0338,s0339,s0353,s0354,s0355,s0356,s0357,s0746|tuple(inventory:tuple(legacy:unversioned_codec,scoped_envelope:integer),p17_recovery:tuple(activation:opaque_bytes,control:integer,inventory:unversioned_codec,stage_proof:unversioned_codec),payload:opaque_bytes)|same_contract_only|yichen-upgrade-{session}/backup-inventory.json,yichen-upgrade-{session}/failed-activation.json,yichen-upgrade-{session}/failed-active-release.json,yichen-upgrade-{session}/failed-data/{file},yichen-upgrade-{session}/failed-next-activation.json,yichen-upgrade-{session}/failed-program/{file},yichen-upgrade-{session}/new-program/{file},yichen-upgrade-{session}/old-data/{file},yichen-upgrade-{session}/old-program/{file},yichen-upgrade-{session}/old-root/active-release.json,yichen-upgrade-{session}/old-root/yichen.exe,yichen-upgrade-{session}/p17-recovery/{file}|s0321,s0322,s0324,s0334,s0337,s0338,s0339,s0348,s0746|s0321,s0322,s0324,s0334,s0335,s0337,s0338,s0353,s0354,s0355,s0356,s0357,s0746|s0321,s0322,s0324,s0334,s0335,s0337,s0338,s0353,s0354,s0355,s0356,s0357,s0746|tuple(inventory:tuple(legacy:unversioned_codec,scoped_envelope:integer[s0353,s0357]),p17_recovery:tuple(activation:opaque_bytes,control:integer[s0334],inventory:unversioned_codec,stage_proof:unversioned_codec),payload:opaque_bytes)|pending_responsibility|s0321,s0322,s0323,s0324,s0334
yichen.runtime/maintenance-journal|MAINTENANCE_BACKUP|portable|-||s0208,s0324,s0327,s0334,s0335,s0348|integer|same_contract_only|yichen-upgrade-{session}/maintenance-journal.interrupted-{id}.json,yichen-upgrade-{session}/maintenance-journal.json,yichen-upgrade-{session}/maintenance-journal.next.json,yichen-upgrade-{session}/maintenance-journal.previous.json|s0208,s0324,s0327,s0334,s0335,s0365|s0208,s0324,s0334,s0335,s0336,s0342,s0348,s0634|s0208,s0324,s0334,s0335,s0336,s0342,s0348,s0634|integer[s0207,s0324,s0335]|pending_responsibility|s0323,s0324
yichen.runtime/maintenance-pending|SYSTEM|system|-||s0209,s0321,s0327,s0334,s0342,s0348,s0353,s0354,s0355,s0356,s0357,s0747|integer|same_contract_only|maintenance-pending.json,maintenance-pending.next.json,p17-recovery-stage-{session}/{file}|s0209,s0321,s0327,s0334,s0337,s0338,s0339,s0340,s0341,s0342,s0348|s0209,s0334,s0342,s0346,s0348,s0353,s0354,s0355,s0356,s0357,s0747|s0209,s0334,s0342,s0346,s0348,s0353,s0354,s0355,s0356,s0357,s0747|integer[s0207,s0334]|pending_responsibility|s0209,s0321,s0327,s0334,s0348
yichen.runtime/postgres-backup|DATA|data_root|-||s0210|integer|same_contract_only|backups/{session}/{file}|s0210|s0210|s0210|integer[s0210]|pending_responsibility|s0210
yichen.runtime/release-manifest|INSTALLATION|installation|-||s0003,s0343,s0347,s0748|integer|same_contract_only|yichen-release-manifest.json|s0003,s0328,s0347|s0003,s0343,s0346,s0347,s0748|s0003,s0343,s0346,s0347,s0748|integer[s0003]|authoritative|s0003
yichen.runtime/release-slots|INSTALLATION|installation|-|leaf:yichen.runtime/active-release,leaf:yichen.runtime/release-manifest|s0316,s0317,s0320,s0325,s0342,s0343,s0344,s0345,s0347,s0348,s0349,s0350,s0747|opaque_bytes|same_contract_only|.r/{id}/{file},releases/{id}/{file}|s0317,s0320,s0321,s0340,s0342,s0345,s0347,s0348|s0316,s0317,s0320,s0325,s0342,s0343,s0344,s0346,s0347,s0349,s0350,s0354,s0355,s0747|s0316,s0317,s0320,s0325,s0342,s0343,s0344,s0346,s0347,s0349,s0350,s0354,s0355,s0747|opaque_bytes|pending_responsibility|s0320,s0342,s0349
yichen.runtime/repair-material|INSTALLATION_PARENT|installation|-|leaf:yichen.runtime/active-release,leaf:yichen.runtime/builtin-model-assets,leaf:yichen.runtime/release-manifest|s0340,s0346,s0347,s0348,s0567,s0571,s0572|tuple(completion:opaque_bytes,journal:integer,payload:opaque_bytes)|same_contract_only|.yc-model-repair-{hash}/done,.yc-model-repair-{hash}/n-{id},.yc-model-repair-{hash}/o-{id},.yc-model-repair-{hash}/r-{id},.yc-model-repair-{hash}/repair.json,.yc-repair-{hash}/done,.yc-repair-{hash}/n-{id},.yc-repair-{hash}/o-{id},.yc-repair-{hash}/r-{id},.yc-repair-{hash}/repair.json,.yr-closed-{id}/done,.yr-closed-{id}/n-{id},.yr-closed-{id}/o-{id},.yr-closed-{id}/r-{id},.yr-closed-{id}/repair.json,.yr-stage-{id}/n-{id},.yr-stage-{id}/repair.json|s0340,s0346,s0347|s0320,s0346,s0347,s0348,s0567,s0571,s0572|s0320,s0346,s0347,s0348,s0567,s0571,s0572|tuple(completion:opaque_bytes,journal:integer[s0347],payload:opaque_bytes)|pending_responsibility|s0346,s0347
yichen.runtime/root-entrypoints|INSTALLATION|installation|-|leaf:yichen.runtime/active-release,leaf:yichen.runtime/release-slots|s0320,s0322,s0325,s0347|opaque_bytes|same_contract_only|check-deps.bat,maintenance.ps1,repair.bat,update-deps.bat,update.bat,yichen.exe|s0322,s0328,s0347|s0320,s0322,s0346|s0320,s0322,s0346|opaque_bytes|derived_with_authority|s0322,s0328
yichen.runtime/root-handoff-staging|INSTALLATION|installation|release-slots|leaf:yichen.runtime/maintenance-pending|s0321,s0322|opaque_bytes|same_contract_only|.r/{id}/.f-active-{id},.r/{id}/.f-next-{id},.r/{id}/.h-{id}/{file},.r/{id}/.h/{file}|s0321,s0322|s0321,s0322|s0321,s0322|opaque_bytes|pending_responsibility|s0321,s0322
yichen.server/license-exchange|DATA|data_root|runtime-descriptor|root:OS_PROTECTED|s0028,s0031|integer|same_contract_only|servers/primary/server-license.ysl,servers/primary/server-license.ysl.next,servers/primary/server-license.ysl.previous|s0028,s0031|s0028,s0031|s0028,s0031|integer[s0031,s0032]|pending_responsibility|s0028,s0031
yichen.server/runtime-descriptor|DATA|data_root|-|root:OS_PROTECTED|s0026,s0028|integer|same_contract_only|servers/primary/server-runtime.json|s0026,s0028|s0026,s0028|s0026,s0028|integer[s0026,s0027]|authoritative|s0026,s0028
yichen.server/sealed-materials|DATA|data_root|runtime-descriptor|root:OS_PROTECTED|s0026,s0030|integer|same_contract_only|servers/primary/server-signing.sealed,servers/primary/tls-private-key.sealed|s0026,s0030|s0026,s0030|s0026,s0030|integer[s0026,s0029]|authoritative|s0026,s0030
yichen.stickers/materials|WORKSPACE|workspace|-||s0070|opaque_bytes|same_contract_only|conversation-stickers/originals/{file},conversation-stickers/small/{file}|s0070|s0070|s0070|opaque_bytes|opaque_authority|s0070
yichen.stickers/sqlite|WORKSPACE|workspace|-|leaf:yichen.stickers/materials|s0070|integer|same_contract_only|conversation-stickers/library.sqlite3|s0070|s0070|s0070|integer[s0070]|authoritative|s0070
yichen.transfer/archived-media|BEICHEN|identity_sidecar|-||s0072|unversioned_codec|same_contract_only|favorites/media-ref-{hash}.json|s0072|s0072|s0072|unversioned_codec|historical_readonly|s0072
yichen.transfer/local-borrowed-attachment-receipts|DATA|person|-|root:USER_ORIGINALS|s0396,s0397|unversioned_codec|same_contract_only|sidecars/beichen/_native-local-conversation-attachments/{person}/{id}.json|s0396|s0396,s0397|s0396|unversioned_codec|pending_responsibility|s0396,s0402
yichen.transfer/receive-cache|BEICHEN|identity_sidecar|-||s0072,s0073,s0213,s0259|integer|same_contract_only|conversation-receive-cache/{file}|s0072,s0073,s0213,s0259|s0072,s0073,s0213,s0259|s0072,s0073,s0213,s0259|integer[s0073,s0074]|pending_responsibility|s0073
yichen.transfer/receiver-blob-cache|WORKSPACE|workspace|-||s0073,s0259,s0260,s0261,s0264|tuple(candidate:integer,manifest:integer,marker:integer,payload:opaque_bytes)|same_contract_only|conversation-media-receivers/receiver-cache-markers/{hash}.json,conversation-media-receivers/staging/{hash}/receiver-cache-candidate-v1.json,conversation-media-receivers/{hash}/objects/files/{id}/content,conversation-media-receivers/{hash}/objects/files/{id}/manifest.json,conversation-media-receivers/{hash}/objects/{id}/content,conversation-media-receivers/{hash}/objects/{id}/manifest.json|s0073,s0259,s0260,s0261,s0264|s0073,s0259,s0260,s0261,s0264|s0073,s0259,s0260,s0261,s0264|tuple(candidate:integer[s0074],manifest:integer[s0260],marker:integer[s0074],payload:opaque_bytes)|pending_responsibility|s0260,s0261,s0264
yichen.transfer/submitted-media|BEICHEN|identity_sidecar|-||s0072,s0073,s0214,s0259|integer|same_contract_only|submitted-media/{file}|s0072,s0073,s0214,s0259|s0072,s0073,s0214,s0259|s0072,s0073,s0214,s0259|integer[s0073,s0075,s0235,s0258]|pending_responsibility|s0073
yichen.transfer/user-data-finalization|DATA|data_root|-||s0076,s0077|unversioned_codec|same_contract_only|postgres/{file}|s0076,s0077|s0076,s0077|s0076,s0077|unversioned_codec|pending_responsibility|s0076,s0077
yichen.visual_assets/metadata-and-originals|IDENTITY|person|-||s0129|tuple(metadata:integer,original:opaque_bytes)|same_contract_only|visual-assets/{file}|s0129|s0129|s0129|tuple(metadata:integer[s0129,s0130],original:opaque_bytes)|authoritative|s0129
yichen.visual_preferences/conversation-workbench|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0430|integer|same_contract_only|localStorage/yichen.workbench-presentation.v1.{person}|s0430|s0430|s0430|integer[s0431]|authoritative|s0430
yichen.visual_preferences/conversation-workbench-branch-bookmarks|WEBVIEW|webview_origin|conversation-workbench|leaf:yichen.conversation_framework/directory-and-permissions,leaf:yichen.identity/profile,leaf:yichen.visual_preferences/conversation-workbench|s0430|unversioned_codec|same_contract_only|localStorage/yichen.workbench-presentation.v1.{person}.branches.{workspace}|s0430|s0430,s0644|s0430,s0644|unversioned_codec|authoritative|s0005,s0430
yichen.visual_preferences/named-palettes|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0199,s0369,s0370|unversioned_codec|same_contract_only|localStorage/yichen.visual-palette-presets.v1.{person}|s0369,s0370|s0369,s0370|s0369|unversioned_codec|authoritative|s0369
yichen.visual_preferences/visual-global|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0199,s0368,s0370|integer|same_contract_only|localStorage/yichen.visual-preferences.v1.{person}|s0199,s0368|s0199,s0368,s0370|s0368|integer[s0199,s0371]|authoritative|s0368
yichen.visual_preferences/visual-instance|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0200|integer|same_contract_only|localStorage/yichen.browser-instance-visual.v2.{person}.{owner},localStorage/yichen.instance-visual.v1.{person}.{owner}|s0200|s0200|s0200|integer[s0200]|authoritative|s0200
yichen.voice/wake-cues|WEBVIEW|webview_origin|-|leaf:yichen.identity/profile|s0195|integer|same_contract_only|idb/yichen.automatic-voice.cues.v1|s0195|s0195|s0195|integer[s0195]|authoritative|s0195
yichen.xingshi.formal/backup-jsonl|USER_ORIGINALS|portable|-||s0090|tuple(full:integer,incremental:integer)|same_contract_only|{filename}|s0090|s0090|s0090|tuple(full:integer[s0090],incremental:integer[s0090])|authoritative|s0090
yichen.xingshi.formal/backup-references|DATA|data_root|-||s0089|unversioned_codec|same_contract_only|runtime_state/xingshi-backup-reference.sqlite3|s0089|s0089|s0089|unversioned_codec|pending_responsibility|s0089
yichen.xingshi.formal/host-artifacts|SYSTEM|system|-||s0096|tuple(checkpoint:integer,host_invocation:integer,target_candidate:unversioned_codec)|same_contract_only|xingshi-formal/host-artifacts/{file}|s0096|s0096|s0096|tuple(checkpoint:integer[s0095],host_invocation:integer[s0095],target_candidate:unversioned_codec)|pending_responsibility|s0096
yichen.xingshi.formal/notices|SYSTEM|system|-||s0087|tuple(database:unversioned_codec,payload:integer)|same_contract_only|xingshi-formal/host-artifacts/notices/terminal-notices.sqlite3|s0087|s0087|s0087|tuple(database:unversioned_codec,payload:integer[s0087])|pending_responsibility|s0087
yichen.xingshi.formal/repair-proposals|DATA|data_root|-||s0088|unversioned_codec|same_contract_only|runtime_state/xingshi-repair-proposals.sqlite3|s0088|s0088|s0088|unversioned_codec|pending_responsibility|s0088"""
_CATALOG_REQUIRED_ROOTS = """APP_LOCAL|external_preserve|app-local/ai-avatar/models|s0006
BEICHEN|whole_data|sidecars/beichen/{person}|s0001
COMMAND_WORKBENCH|external_preserve|os-local-appdata/YichenCommandWorkspaces/{hash}/workbench|s0627,s0628
DATA|whole_data|resolved-data-root|s0001
IDENTITY|whole_data|identities/{person}|s0002
INSTALLATION|maintenance_control|stable-installation-root|s0003
INSTALLATION_PARENT|maintenance_control|canonical-installation-parent|s0346,s0347
MAINTENANCE_BACKUP|external_preserve|user-selected-maintenance-backup-root|s0207
MANAGED_INSTALLATION|external_preserve|canonical-installation-parent/yc-{hash}|s0309,s0315
OFFICIAL_CLI_PROFILES|external_preserve|os-local-appdata/YiChen/OfficialCliAgents/{hash}|s0001,s0247,s0573,s0661,s0681,s0687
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
s0043|apps/yichen-desktop/src-tauri/src/interconnect_network.rs|rust:items:const.NETWORK_DEFAULT_FORMAT_VERSION,const.NETWORK_SCOPED_FORMAT_VERSION,const.SETTINGS_SLOT_A,const.SETTINGS_SLOT_B,const.UPDATE_TRANSACTION_JOURNAL_FILE,fn.journal_format_version,fn.load_or_recover_settings,fn.read_slot,fn.read_update_journal,fn.settings_format_version,impl.DurableNetworkUpdateJournal,impl.PersistedNetworkSettings,impl.SavedServerCandidates,struct.DurableNetworkUpdateJournal,struct.PersistedNetworkSettings,struct.SavedServerCandidates
s0044|apps/yichen-desktop/src-tauri/src/personal_conversation_commands/pending_intents.rs|rust:items:enum.GroupOperation,fn.advance_publish_schema,fn.child_directory,fn.contains_reply,fn.empty,fn.for_remote,fn.for_scope,fn.load,fn.locked,fn.prepare,fn.prepare_content,fn.prepare_file,fn.prepare_group,fn.read,fn.save,fn.select,fn.validate_author,fn.validate_content,fn.validate_file,fn.validate_group,fn.validate_request,struct.PendingContentIntent,struct.PendingFileIntent,struct.PendingGroupIntent,struct.PendingIntent,struct.PendingIntentStore,struct.Wire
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
s0058|core/beichen_hub/application.py|python:items:class.Module01RuntimeSettings,method.RuntimeHubSettingsStore._module01_runtime_from_payload,method.RuntimeHubSettingsStore._read_from_disk,method.RuntimeHubSettingsStore._write,method.RuntimeHubSettingsStore.load_ocr_default,method.RuntimeHubSettingsStore.update_module01_runtime,method.RuntimeHubSettingsStore.write_agent_config,method.RuntimeHubSettingsStore.write_ocr_default
s0059|core/beichen_hub/application.py|python:items:method.BeichenApplication._load_automation_settings,method.BeichenApplication._validated_automation_settings,method.BeichenApplication._write_automation_settings
s0060|core/beichen_hub/native_frontend.py|python:items:class.NativeFrontendSettingsStore
s0061|core/beichen_hub/model_roles.py|python:items:function._unique_role_object,method.ModelRoleSettings._normalize,method.ModelRoleSettings._read,method.ModelRoleSettings._validate_binding,method.ModelRoleSettings._write,method.ModelRoleSettings.runnable_binding
s0062|core/beichen_hub/connectors/framework.py|python:items:class.FrameworkSettings,method.FrameworkSettingsStore.load,method.FrameworkSettingsStore.update
s0063|core/beichen_hub/connectors/napcat.py|python:items:class.NapCatAgentOutputConfig,class.NapCatContentSafetyConfig,class.NapCatForwardConfig,class.NapCatMediaConfig,class.NapCatOutboundTarget,class.NapCatQQSettings,class.NapCatRateLimitConfig,class.NapCatReplyConfig,class.NapCatReverseWebSocketConfig,class.NapCatSegmentationConfig,class.NapCatSpeechConfig,class.NapCatWhitelistConfig,class.NapCatWorkModeOverride,method.NapCatSettingsStore._write,method.NapCatSettingsStore.load
s0064|core/beichen_hub/tools/vision_control/settings.py|python:items:class.VisionControlSettings,method.VisionControlSettingsStore._from_mapping,method.VisionControlSettingsStore.load,method.VisionControlSettingsStore.save
s0065|core/beichen_hub/sequence_protocol/management.py|python:items:method.ProtocolCompositionAuthor._candidate,method.ProtocolCompositionAuthor._connect,method.ProtocolCompositionAuthor._register_candidate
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
s0078|core/beichen_hub/conversation_history.py|python:items:function._canonical_native_session_mutation,function._decode_history_message,function._decode_history_session,function._native_session_summary,function._strict_json_object,function._valid_history_attachment,function._valid_history_block,function._valid_history_progress,function._valid_native_session_identifier,method.ConversationHistoryStore.__init__,method.ConversationHistoryStore._migrate_system_message_role,method.ConversationHistoryStore._record_message,method.ConversationHistoryStore._require_open_native_session,method.ConversationHistoryStore._validate_native_session_scope,method.ConversationHistoryStore.list_native_sessions,method.ConversationHistoryStore.mutate_native_session,method.ConversationHistoryStore.require_open_native_session
s0079|apps/yichen-desktop/src-tauri/src/beichen_conversation_queue.rs|rust:items:fn.load_ledger,fn.persist_ledger,fn.reconcile_record_values,struct.DurableConversationLedger,struct.DurableConversationRecord,struct.QuarantinedConversationRecord
s0080|apps/yichen-desktop/src-tauri/src/beichen_conversation_inbox.rs|rust:items:fn.load_ledger,fn.load_repair_evidence_ledger,fn.persist_ledger,fn.persist_repair_evidence_ledger,struct.ConversationTerminalDelivery,struct.ConversationTerminalLedger,struct.QuarantinedTerminalRecord,struct.RepairConversationEvidence,struct.RepairEvidenceLedger
s0081|apps/yichen-desktop/src-tauri/src/beichen_workbench_delivery.rs|rust:items:fn.open,fn.required,struct.DeliveryBinding,struct.PreparedSubmission,struct.PreparedTaskInput,struct.PreparedTaskSkillIdentity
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
s0108|core/yichen_llm_workbench/v2/control_settings.py|python:items:class.ControlSettingsAuthorityDocument,class.DurableSettingsApplyReceipt,class.SettingChange,method.WorkbenchV2SettingsStore._effective_settings,method.WorkbenchV2SettingsStore._load_authority,method.WorkbenchV2SettingsStore._materialize_patch,method.WorkbenchV2SettingsStore._write_authority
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
s0139|apps/yichen-desktop/src-tauri/src/layout.rs|rust:items:const.BROWSER_MODULE_STORAGE_EPOCH,const.MAX_BROWSER_CUTOVER_BYTES,const.MAX_BROWSER_SNAPSHOT_DIGESTS,const.MAX_LAYOUT_SNAPSHOT_BYTES,const.RETAINED_BROWSER_LAYOUT_DIRECTORY,fn.browser_cutover_path,fn.browser_layout_source_requires_retention,fn.deserialize_snapshot,fn.layout_snapshot_digest,fn.load_snapshot,fn.migrate_legacy_snapshot,fn.prepare_browser_layout_sources,fn.publish_browser_snapshot_digest,fn.publish_retained_browser_layout,fn.read_browser_cutover,fn.read_layout_snapshot_bytes,fn.read_snapshot_candidate,fn.remove_instance_projection,fn.replace_snapshot_file,fn.replace_snapshot_with_retention,fn.retire_legacy_browser_projections,fn.snapshot_contains_browser,fn.snapshot_path,fn.snapshot_recovery_path,fn.write_snapshot,fn.write_synced_file,struct.BrowserLayoutCutover,struct.LayoutSnapshotCandidate,struct.LegacyDesktopLayoutSnapshot,struct.RetainedBrowserLayoutSource
s0140|core/beichen_hub/xingshi_graph/design_store.py|python:items:definition.WORKSPACE_LAYOUT_VERSION,function._normalize_node_payload,function._normalize_table_payload,method.XingshiDesignWorkspace._load,method.XingshiDesignWorkspace._write_locked
s0141|crates/yichen-notebook/src/lib.rs|rust:items:const.DATABASE_NAME,const.STORE_VERSION,fn.bounded_json,fn.checkpoint_clear_guarded,fn.checkpoint_guarded,fn.checkpoints,fn.commit_fingerprint,fn.commit_guarded,fn.database_path,fn.decode_recovery_intent,fn.ensure_private_directory,fn.existing_store_version,fn.fingerprint,fn.get,fn.initialize_store,fn.inspect,fn.inspect_guarded,fn.list,fn.load_checkpoint,fn.next_revision,fn.office_commit_fingerprint,fn.open,fn.operation,fn.parse,fn.record_operation,fn.reject_link,fn.replay,fn.template_commit_guarded,fn.template_delete_guarded,fn.templates,fn.validate_checkpoint,fn.validate_document,fn.validate_existing_document,fn.validate_existing_owner_before_write,fn.validate_key,fn.validate_operation_document,fn.validate_operation_result,fn.validate_recovery_intent,fn.validate_revision,fn.validate_stored_payloads,fn.workspace_directory
s0142|crates/yichen-notebook/src/lib.rs|rust:const:STORE_VERSION
s0143|apps/yichen-desktop-ui/src/modules/notebook/repository.ts|typescript:items:CheckpointInput,NotebookRepository,SaveOptions,legacyDocument
s0144|apps/yichen-desktop-ui/src/tools/document-core/contracts.ts|typescript:items:CanvasData,CanvasNode,DocumentNote,ElementData,FlowData,Json,LeafAnchor,LeafDocument,LeafReferenceLocation,NativeSnapshot,NotebookAsset,NotebookDocument,PageSpec,PageTemplate,PageUnit
s0145|apps/yichen-desktop-ui/src/tools/document-core/document-model.ts|typescript:items:assertDimension,assertFlow,assertHyperlink,assertImageUrl,assertJsonTree,assertLeafAnchor,assertPage,assertPassiveControl,assertSafeSvg,assertSize,checkedTableRows,date,decodeNative,decodeNativeSnapshot,encodeNative,encodeNativeSnapshot,fail,identifier,object,own,parseSnapshot,revision,snapshotLimits,text,validateDocument,validateNativeSnapshot,validateTemplate,visitElements
s0146|apps/yichen-desktop-ui/src/tools/document-core/native-codec.ts|typescript:module
s0147|apps/yichen-desktop-ui/src/modules/notebook/instance-service.ts|typescript:items:NotebookInstanceBinding,NotebookSourceOpenInput,NotebookSourceOpenOutcome,OpenCommon,SourceEntry,closeNotebookSource,enabledCapabilities,exportNotebookBytes,inputReferences,openNotebookSource,releaseSourceReferences,scopeKey,scopeVersion,showSource
s0148|apps/yichen-desktop/src-tauri/src/multimedia_store.rs|rust:items:enum.PlaylistAvailability,enum.PlaylistResourceRef,fn.read_slots,fn.validate_playlists,struct.Playlist,struct.PlaylistEntry,struct.PlaylistSnapshot,struct.StoredSnapshot
s0149|apps/yichen-desktop/src-tauri/src/multimedia_store.rs|rust:const:SCHEMA_VERSION
s0150|apps/yichen-desktop-ui/src/modules/multimedia/adapters/desktop-playlists.ts|typescript:module
s0151|apps/yichen-desktop/src-tauri/src/component_user_data.rs|rust:items:fn.append_segments,fn.atomic_replace_in_root,fn.atomic_replace_in_root_with_commit,fn.atomic_replace_in_root_with_publish,fn.blank_data_path,fn.delete_from_root,fn.ensure_component_root,fn.ensure_plain_directory,fn.ensure_relative_directories,fn.ensure_tree_has_no_links,fn.existing_component_root,fn.existing_relative_target,fn.list_from_root,fn.plain_directory_exists,fn.publish_component_user_data_file,fn.read_from_root,fn.relative_segments,fn.valid_path_segment,fn.validate_component_id,fn.validate_person_id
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
s0178|crates/yichen-resource/src/invalid_credential_resolution.rs|rust:items:fn.apply_invalid_credential_resolution_file,fn.apply_journaled_replacement,fn.build_invalid_credential_resolution_intent,fn.inspect_invalid_credential_resolution_file,fn.invalid_credential_resolution_intent_sha256,fn.target_reconcile_result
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
s0199|apps/yichen-desktop-ui/src/design/visual-preferences.ts|typescript:items:ConversationBubbleColors,ConversationBubbleRole,GlobalVisualSurfaces,VisualBackgroundAppearance,VisualBackgroundMode,VisualPreferences,VisualSlideshow,VisualSlideshowOrder,VisualSolidAppearance,VisualSurfaceId,VisualThemeId,defaultGlobalVisualColors,defaultGlobalVisualSurfaces,defaultVisualPreferences,emptySlideshow,isRecord,legacyDarkDefaultSurfaces,migrateLegacyDefaultAppearance,normalizeAssetId,normalizeAssetIds,normalizeGlobalVisualSurfaces,normalizeHexColor,normalizeInteger,normalizeOpacity,normalizeVisualPreferences,normalizeVisualSolidAppearance,normalizeVisualSurfaceAppearance,parseConversationBubbleColors,parseHexColor,previousQionghuaWhiteColors,qionghuaBeforeChromeRefinement,resolveDisplayVisualSurfaces,resolveGlobalVisualSurfaces,visualAssetIdsForMode,visualSurfaceIds
s0200|apps/yichen-desktop-ui/src/design/instance-visual-preferences.ts|typescript:items:BrowserVisualPreferences,InstanceVisualPreferences,InstanceVisualSlot,normalizeBrowserVisualPreferences,normalizeInstanceVisualPreferences,readStored,storageKey,validateBrowserOwner,validatePersonAndOwner,validateRichOwner,writeStored
s0201|apps/yichen-desktop-ui/src/components/profile/profile-store.ts|typescript:items:ProfileEnvelope,ProfileSnapshot,parseProfileEnvelope,profileChecksum,profileStorageKeys
s0202|apps/yichen-desktop-ui/src/modules/local-files/local-files-pending-reference.ts|typescript:items:LocalFileOperationReference,LocalFilesPendingReferences,STORAGE_KEY,valid
s0203|apps/yichen-desktop-ui/src/components/resources/resource-manager-view.tsx|typescript:items:ResourceStage1DirectReviewDraft,ResourceStage1StructureReviewDraft,Stage1ReviewDraftRecovery,readStage1ReviewRecovery,resourceStage1DirectDraftFromRecovery,stage1ReviewRecoveryKey,writeStage1ReviewRecovery
s0204|apps/yichen-desktop-ui/src/modules/ai-avatar/settings.ts|typescript:items:aiAvatarSettingsStorageKey,loadAiAvatarSettings,migrateLegacyBubbles,migrateLegacyLive2dSettings,normalizeAiAvatarSettings,normalizeAiAvatarSettingsUnchecked,normalizeBubbles,normalizeDesktopPetSettings,normalizeLive2dSettings,normalizeModeSettings,normalizeVrm3dSettings,saveAiAvatarSettings
s0205|apps/yichen-desktop-ui/src/modules/planning/view-preferences.ts|typescript:module
s0206|apps/yichen-maintenance/src/activation.rs|rust:items:fn.decode_descriptor,fn.read_active_record,fn.validate_descriptor,fn.write_active_release,struct.ActiveRelease
s0207|apps/yichen-maintenance/src/transaction.rs|rust:items:enum.LegacyBrowserCleanupOutcome,struct.LegacyBrowserCleanupReceipt,struct.MaintenanceJournal,struct.PendingUpdate,struct.ProgramOnlyValidation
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
s0229|core/beichen_hub/capabilities/tool_package_author.py|python:items:method.ToolPackageAuthor._commit_registration,method.ToolPackageAuthor._commit_withdrawal,method.ToolPackageAuthor._connect,method.ToolPackageAuthor._head,method.ToolPackageAuthor._publish_workbench_revision,method.ToolPackageAuthor._read,method.ToolPackageAuthor._read_workbench_revision_receipt,method.ToolPackageAuthor._save_operation,method.ToolPackageAuthor._stage_workbench_revision,method.ToolPackageAuthor.registration_still_current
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
s0247|core/beichen_hub/application.py|python:items:method.BeichenApplication.__init__,method.BeichenApplication._reload_llm_core_or_rollback
s0248|core/llm_core/search_channels.py|python:items:class._ResolvedSearchChannel,class._SearchCatalog,class._SearchChannel,class._SearchPrimary,class._SearchSettings,method.BeichenSearchChannels.__init__,method.BeichenSearchChannels._apply_legacy,method.BeichenSearchChannels._apply_locked,method.BeichenSearchChannels._read,method.BeichenSearchChannels._snapshot,method.BeichenSearchChannels._write,method.BeichenSearchChannels.apply,method.BeichenSearchChannels.apply_from_native_editor,method.BeichenSearchChannels.bind_channel_mutations,method.BeichenSearchChannels.read_configuration,method.BeichenSearchChannels.safety_projection
s0249|core/llm_core/search_channels.py|python:literal-field:_SearchSettings.schema_version
s0250|core/beichen_hub/capabilities/engineering/documents.py|python:class:EngineeringDocumentService
s0251|core/beichen_hub/capabilities/engineering/filesystem.py|python:items:class.EngineeringFileService,function._file_write_lock
s0252|core/beichen_hub/capabilities/engineering/scope.py|python:items:class.EngineeringScopeResolver,class.ResolvedEngineeringPath
s0253|core/beichen_hub/capabilities/engineering/provider.py|python:items:method.EngineeringCapabilityProvider.__init__
s0258|crates/yichen-transfer/src/conversation_submitted_media.rs|rust:const:CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3
s0259|crates/yichen-transfer/src/conversation.rs|rust:items:definition.DEFAULT_INTERNAL_FILE_CACHE_RETENTION_MS,fn.default,fn.new_with_cache_retention,struct.ConversationAttachmentCacheRetention
s0260|crates/yichen-transfer/src/conversation_media.rs|rust:items:fn.new,fn.new_with_receiver_cache_retention,fn.object_directory,fn.stage_directory,fn.validate_retirement_receipt,struct.ConversationMediaSnapshotStore,struct.UploadManifest
s0261|crates/yichen-transfer/src/conversation_media_cache.rs|rust:items:fn.cache_marker_path,fn.cache_pin,fn.check_receiver_cache_budget,fn.has_pending_receiver_blob,fn.prepare_receiver_cache_candidate,fn.purge_completed_receiver_cache,struct.CacheMarker,struct.Candidate
s0262|core/beichen_hub/data_chart_toolkit/source_registry.py|python:items:class.ChartSourceRegistry,class.ExternalChartSourceLifecycle,function._fingerprint,function._identity,function._json_object,function._read,function._write_ownership,function.inspect_png,function.owned_path
s0263|core/beichen_hub/data_chart_toolkit/service.py|python:items:class.ExternalChartExecution,method.DataChartService.__init__,method.DataChartService._attach_images,method.DataChartService._execute_scoped,method.DataChartService._external_scope,method.DataChartService._materialize_image,method.DataChartService.admit_external_source,method.DataChartService.execute,method.DataChartService.execute_external_design,method.DataChartService.maintain_sources,method.DataChartService.outgoing_path,method.DataChartService.owns_source_retention,method.DataChartService.settle_external_source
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
s0312|apps/yichen-maintenance/src/updates/github.rs|rust:items:fn.access_token,fn.authorize,fn.authorize_with_code,fn.reference,fn.refresh_once,fn.store_tokens,fn.token_response,struct.Tokens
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
s0325|apps/yichen-maintenance/src/manifest.rs|rust:items:enum.ProgramOnlyTransition,fn.catalog_path,fn.classify_program_only_transition,fn.classify_verified_setup_transition,fn.valid_program_path,fn.validate_previous_support,fn.validate_update_package_profile,impl.ProgramOnlyTransition,struct.ReleaseActivation
s0326|apps/yichen-maintenance/src/installer_upgrade.rs|rust:items:fn.finish_automatic_backup,struct.InstallerUpgradeResult
s0327|apps/yichen-maintenance/src/tree.rs|rust:items:fn.atomic_write_json,fn.durable_write_bytes,fn.durable_write_json,fn.write_atomic
s0328|apps/yichen-maintenance/src/install.rs|rust:items:fn.copy_private_program,fn.install,fn.install_archive,fn.install_fresh
s0329|apps/yichen-maintenance/src/managed/archive/python_tar.rs|rust:items:fn.extract_python_tar,fn.member,fn.walk
s0330|apps/yichen-maintenance/src/dependencies.rs|rust:items:fn.bundled_reviewer,fn.bundled_reviewer_locks,fn.inspect_installed_dependencies,fn.inspect_scope,fn.locate,fn.v2_packaging_valid,impl.DependencyCatalog,struct.ArtifactStatus,struct.DependencyReport
s0331|core/beichen_hub/framework_sessions.py|python:module
s0334|apps/yichen-maintenance/src/transaction/p17_recovery.rs|rust:module
s0335|apps/yichen-maintenance/src/transaction.rs|rust:items:fn.read_verified_inventory,fn.require_rollback_available,fn.rollback_update_with,struct.DirectoryIdentity,struct.P17BootstrapBinding
s0336|apps/yichen-maintenance/src/manifest/p17_bootstrap.rs|rust:module
s0337|apps/yichen-maintenance/src/tree.rs|rust:items:fn.check_post_dat_batch,fn.copy_cold_data_for_p17,fn.copy_tree_scoped,fn.inventory_after_dat,fn.inventory_scoped,fn.inventory_with_file_checks,fn.p17_data_dacl_sha256
s0338|apps/yichen-maintenance/src/copy_security.rs|rust:items:fn.apply_and_verify,fn.capture,fn.member_dacl_sha256
s0339|crates/yichen-file-native/src/windows/copied_dacl.rs|rust:items:fn.apply,fn.apply_durable,fn.apply_private_copy,fn.apply_to,fn.apply_to_durable,fn.copy_attributes,fn.supported_dacl
s0340|crates/yichen-file-native/src/windows/directory_move.rs|rust:fn:move_child_write_through
s0341|crates/yichen-file-native/src/windows.rs|rust:fn:nt_open_with_access_options
s0342|apps/yichen-maintenance/src/transaction/retention.rs|rust:module
s0343|apps/yichen-maintenance/src/manifest/fast_program.rs|rust:module
s0344|apps/yichen-maintenance/src/installer_program.rs|rust:items:fn.archive_part_paths,fn.bind_installer_preview,fn.find_asset_root,fn.fresh_from_args,fn.open_archive,fn.open_installer_archive,fn.prepare,fn.prepare_from_args,fn.read_descriptor,fn.require_descriptor_release,fn.require_disjoint_archive_paths,fn.validate_archive,struct.InstallerProgram
s0345|crates/yichen-file-native/src/windows/staged_file_writer.rs|rust:module
s0346|apps/yichen-maintenance/src/repair.rs|rust:module
s0347|apps/yichen-maintenance/src/repair/files.rs|rust:module
s0348|apps/yichen-maintenance/src/transaction.rs|rust:items:enum.UpdateEntry,fn.apply_cold_with_precommit_approval,fn.apply_installer_update_with_approval,fn.apply_program_update,fn.apply_program_update_deferred,fn.apply_program_update_with_launch,fn.apply_update_with_approval,fn.classify_new_transaction,fn.inspect_installer_request,fn.inspect_owner_data,fn.inspect_request,fn.inspect_signed_desktop_request,fn.inspect_start,fn.read_verified_inventory,fn.recheck_installer_selection,fn.remove_pending_update,fn.require_local_024_backup_plan,fn.require_rollback_available,fn.retains_deferred_owner_backup,fn.validate_inspection,fn.validate_journal_binding,fn.validate_journal_location,fn.validate_local_021_inspection,fn.validate_local_022_inspection,fn.validate_local_024_inspection,fn.validate_owner_forward_inspection,fn.validate_program_only_receipt,struct.Local023To024Binding,struct.MaintenanceJournal
s0349|apps/yichen-maintenance/src/activation.rs|rust:fn:inspect_short_slot_with_retention
s0350|apps/yichen-maintenance/src/tree.rs|rust:items:fn.installed_program_inventory,fn.program_shape,fn.reject_resource_payload_scoped
s0351|apps/yichen-maintenance/src/installer_upgrade/cli.rs|rust:items:fn.parse,fn.preview_ini,fn.result_ini,fn.run
s0352|apps/yichen-maintenance/src/installer_upgrade.rs|rust:items:fn.execute_installer_upgrade_with_archive,fn.prepare_plan_with_confirmation,fn.preview_with_archive,impl.VerifiedCandidateHelper,struct.InstallerUpgradePlan,struct.VerifiedCandidateHelper
s0353|apps/yichen-maintenance/src/data_scope.rs|rust:module
s0354|apps/yichen-maintenance/src/cold.rs|rust:items:enum.Proof,impl.ColdLease
s0355|apps/yichen-maintenance/src/cold/release.rs|rust:module
s0356|apps/yichen-maintenance/src/tree.rs|rust:items:fn.copy_scoped_cold_data,fn.inventory_live_data,fn.inventory_with_evidence,fn.live_cold_data_inventory,fn.live_data_file_inventory,fn.live_data_inventory,fn.live_data_shape,fn.snapshot_data_inventory
s0357|apps/yichen-maintenance/src/transaction.rs|rust:items:enum.InventoryContext,fn.decode_backup_inventory,fn.for_transition,fn.hash_inventory_files,fn.prove_space_budget,fn.require_browser_backup_scope,fn.verify_snapshot_inventory,fn.verify_unchanged_data,fn.verify_unchanged_data_against,struct.ScopedBackupInventory,struct.UpdateBackupPlan
s0358|core/beichen_hub/system_event_journal.py|python:module
s0359|apps/yichen-desktop/src-tauri/src/diagnostics/support_log.rs|rust:module
s0360|apps/yichen-desktop/src-tauri/src/diagnostics/support_log.rs|rust:const:SCHEMA_VERSION
s0361|apps/yichen-desktop/src-tauri/src/diagnostics.rs|rust:items:definition.BEICHEN_SUPPORT_DIRECTORY,fn.yichen_support_logs_open,impl.DesktopDiagnosticsState
s0362|core/beichen_hub/xingshi_graph/config/xingshi_graph.json|json:document
s0363|apps/yichen-desktop/src-tauri/src/browser/storage.rs|rust:items:const.OWNER_MARKER_SCHEMA_VERSION,enum.BrowserDirectoryRole,fn.for_directory,fn.name,fn.open_leaf,fn.open_owned_child,fn.open_profile,fn.open_service_storage,fn.publish_owned_child,fn.require_canonical_path,fn.validate_owner_marker,struct.BrowserDirectoryOwnerMarker,struct.BrowserNativeDirectoryIdentity
s0364|apps/yichen-desktop/src-tauri/src/browser_service/host.rs|rust:items:fn.authenticated_browser_owner,fn.open
s0365|apps/yichen-maintenance/src/transaction/legacy_browser_cleanup.rs|rust:module
s0366|core/beichen_hub/prompting/persona_store.py|python:items:class._GovernedApplyRecord,definition._GovernedApplySha256,method.JsonPersonaStateStore.__init__,method.JsonPersonaStateStore._commit_governed_apply,method.JsonPersonaStateStore._find_governed_apply_revision,method.JsonPersonaStateStore._governed_apply_receipt_path,method.JsonPersonaStateStore._promote_governed_apply,method.JsonPersonaStateStore._read_governed_apply_record,method.JsonPersonaStateStore._reconcile_pending_governed_apply
s0367|core/beichen_hub/governance/content_apply.py|python:items:function._canonical_json_sha256,function._owner_receipt_hash,method.ContentApplyOwner.execute
s0368|apps/yichen-desktop-ui/src/platform/visual-preferences-storage.ts|typescript:items:hasBooleanReduceMotion,storageKey,storagePrefix,systemDefault,visualPreferencesStorage
s0369|apps/yichen-desktop-ui/src/design/custom-color-palettes.ts|typescript:items:COLOR_PALETTE_NAME_LIMIT,CustomColorPalette,HEX_COLOR,STORAGE_PREFIX,UNSAVED_PALETTE_LABEL,createCustomColorPalette,decodeColorPair,decodePalettes,isRecord,loadCustomColorPalettes,paletteNameKey,reservedNameKeys,storageKey,validName
s0370|apps/yichen-desktop-ui/src/design/color-themes.ts|typescript:items:COLOR_THEMES,ColorPalette,applyColorPalette,applyColorTheme,relativeLuminance,resolveConversationBubbleColors,snapshotColorPalette,surfacePalette
s0371|apps/yichen-desktop-ui/src/design/visual-preferences.ts|typescript:literal:VISUAL_PREFERENCES_SCHEMA_VERSION
s0372|apps/yichen-desktop/src-tauri/src/channel_catalog.rs|rust:fn:paths
s0373|core/llm_core/contracts.py|python:items:class.ChannelConfig,class.ChannelsConfig
s0374|core/llm_core/config_store.py|python:items:method.ConfigStore.__init__,method.ConfigStore._reconcile_channel_roles,method.ConfigStore.bind_channel_mutations,method.ConfigStore.channel_mutation_scope,method.ConfigStore.channel_transaction,method.ConfigStore.initialize_channels,method.ConfigStore.load_registered_channels,method.ConfigStore.next_channels,method.ConfigStore.write_channel_transaction
s0375|core/llm_core/channel_registry.py|python:items:method.ChannelRegistry.__init__,method.ChannelRegistry.apply,method.ChannelRegistry.initialize,method.ChannelRegistry.snapshot
s0377|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost.__init__
s0378|core/conversation_framework/storage.py|python:items:class.AdditionalDirectoryGrant,class.Catalog,class.CatalogStore,class.MutationRecord,class.ProjectDirectoryRecord,class.ProjectPluginBinding,class.ProjectRecord,class.SessionRecord,function.design_create_key,function.design_session_create_key
s0379|core/conversation_framework/storage.py|python:literal-field:Catalog.version
s0380|core/conversation_framework/permission_policy.py|python:items:class.PermissionPolicy,class.SubjectCeiling,class.SubjectPolicy
s0381|core/conversation_framework/owner.py|python:items:method.ConversationFramework.__init__,method.ConversationFramework._recover_history_id,method.ConversationFramework.recover_cleanup
s0382|core/yichen_llm_workbench/v2/conversations/history.py|python:items:class.ConversationHistory,class._HistoryIndex,function._decode_event,function._encode_event,function._event_version
s0383|core/yichen_llm_workbench/v2/agent_runtime/queue.py|python:items:function.empty_queue,function.queue_event,function.validate_queue_event
s0384|core/yichen_llm_workbench/v2/conversations/agents.py|python:items:class.AgentDirectory,class.AgentRecord,function._load_record
s0385|core/conversation_framework/directory_grants.py|python:class:ProjectDirectoryAuthority
s0386|core/conversation_framework/attachments.py|python:items:class.ConversationAttachments,class.SelectedFile
s0387|core/conversation_framework/sequence_preference.py|python:class:SequencePreference
s0388|core/yichen_llm_workbench/v2/plugins/catalog.py|python:items:class.PluginCatalog,class.PluginEntry,class.PluginReceipt,class.PluginRegistry,class.PluginSelection
s0389|core/yichen_llm_workbench/v2/plugins/catalog.py|python:literal-field:PluginRegistry.version
s0390|core/conversation_framework/plugins.py|python:items:method.PluginConversationPort.__init__,method.PluginConversationPort._apply,method.PluginConversationPort._selection,method.PluginConversationPort.commit_repository_package,method.PluginConversationPort.forget_deleted_conversations,method.PluginConversationPort.repository_delivery_receipt
s0391|core/yichen_llm_workbench/v2/plugins/mcp_registry.py|python:items:class.MCPStoredRoute,class._Registry,method.PluginMCPRegistry.__init__,method.PluginMCPRegistry._commit,method.PluginMCPRegistry._state,method.PluginMCPRegistry._write,method.PluginMCPRegistry.forget_plugin
s0392|core/yichen_llm_workbench/v2/plugins/mcp_registry.py|python:literal-field:_Registry.version
s0393|core/yichen_llm_workbench/v2/plugins/mcp_host.py|python:class:MCPAttemptStore
s0394|core/yichen_llm_workbench/v2/interactive_voice.py|python:items:method.ConversationVoiceService.__init__,method.ConversationVoiceService._admit,method.ConversationVoiceService._discard,method.ConversationVoiceService._durable,method.ConversationVoiceService._existing,method.ConversationVoiceService._run,method.ConversationVoiceService._store
s0395|core/yichen_llm_workbench/v2/sidecar_runtime.py|python:items:method.WorkbenchV2SidecarRuntime.start
s0396|crates/yichen-transfer/src/conversation_local_attachments.rs|rust:items:fn.borrowed_directory,fn.borrowed_record,fn.discard_local_borrowed_attachment,fn.stage_local_conversation_user_files,fn.write_record,struct.BeichenLocalAttachmentScope,struct.BorrowedRecord
s0397|crates/yichen-files/src/exact_local_read.rs|rust:struct:ExactLocalFileRead
s0398|core/yichen_llm_workbench/v2/config.py|python:items:class.WorkbenchV2Settings
s0399|core/yichen_llm_workbench/v2/agent_runtime/context.py|python:items:function.checkpoint_identity,function.exchange_projection,function.source_digest,function.valid_rollout_event
s0400|core/yichen_llm_workbench/v2/agent_runtime/ledger.py|python:function:valid_ledger_event
s0401|core/beichen_hub/search_channels.py|python:class:BeichenSearchChannels
s0402|crates/yichen-runtime/src/data_root.rs|rust:items:enum.DataDirectory,impl.DataDirectory
s0403|core/yichen_llm_workbench/v2/web_management.py|python:class:SharedWorkbenchWebConfiguration
s0404|core/yichen_llm_workbench/v2/production_config.py|python:function:prepare_workbench_v2_configuration
s0405|core/conversation_framework/engineering_files.py|python:class:EngineeringBackups
s0406|core/conversation_framework/engineering.py|python:items:method.EngineeringEffects.__init__,method.EngineeringEffects.execute
s0407|core/conversation_framework/additional_directories.py|python:items:method.AdditionalDirectories._commit,method.AdditionalDirectories._view,method.AdditionalDirectories.dispatch,method.AdditionalDirectories.request
s0408|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost._delete_conversation_resources
s0409|core/yichen_llm_workbench/v2/identity_contracts.py|python:class:AgentNameSnapshot
s0410|core/yichen_llm_workbench/v2/name_catalog.py|python:items:function._name_tokens,function._numbered_snapshot,function.available_name_snapshots
s0411|core/conversation_framework/engineering_files.py|python:assignment:_BACKUP_RECEIPT_VERSION
s0412|core/beichen_hub/sequence_protocol/repo_install.py|python:items:function._verify,method.SequenceRepositoryOwner._commit,method.SequenceRepositoryOwner._operation,method.SequenceRepositoryOwner._receipt
s0413|core/beichen_hub/sequence_protocol/package_portable.py|python:items:function._commit,function.candidate_path,function.import_portable,function.verify_directory
s0414|crates/yichen-mod-store/src/lib.rs|rust:fn:mod_store_migration_set
s0415|crates/yichen-mod-store/src/owned_delivery.rs|rust:module
s0416|crates/yichen-mod-store/src/component_runtime/model.rs|rust:items:struct.RuntimeMemberDigest,struct.RuntimeOwnerIdentity,struct.RuntimeReviewEvidence,struct.RuntimeReviewMaterial
s0417|apps/yichen-desktop/src-tauri/src/mod_store_owned_archive.rs|rust:module
s0418|core/yichen_llm_workbench/v2/conversations/provider_protocol.py|python:items:class.ProviderProtocolRecords,function._id,function.protocol_key,function.valid_material
s0419|core/conversation_framework/owner.py|python:items:method.ConversationFramework._finish_child_cleanup,method.ConversationFramework._finish_deletion,method.ConversationFramework._logical_session_removes_project,method.ConversationFramework._read_provider_protocol,method.ConversationFramework._write_provider_protocol
s0420|core/conversation_framework/project_usage.py|python:items:class.ProjectUsageStore,class.UsageSource,function._fact,function._valid_archived_counts,function.owner_scope
s0421|core/conversation_framework/project_usage.py|python:assignment:_ARCHIVE_VERSION
s0422|core/conversation_framework/owner.py|python:items:method.ConversationFramework._stage_child_usage,method.ConversationFramework._usage_source,method.ConversationFramework.project_usage
s0423|core/conversation_framework/engineering_recovery.py|python:items:method.EngineeringRecovery._context,method.EngineeringRecovery._target,method.EngineeringRecovery.dispatch
s0424|core/beichen_hub/channel_management.py|python:class:BeichenChannelManagement
s0425|core/beichen_hub/channel_mutations.py|python:class:BeichenChannelMutations
s0426|core/yichen_llm_workbench/v2/plugins/interactive_data.py|python:items:class.PageDataScope,class.PluginPageData,class._PageData,class._PageDataFile
s0427|core/yichen_llm_workbench/v2/plugins/interactive_data.py|python:literal-field:_PageDataFile.version
s0428|core/yichen_llm_workbench/v2/plugins/interactive_page.py|python:items:class.PageCollection,class.PageRecord,class.PluginPageDefinition,class._RecordValues,definition.PageValues,function.parse_interactive_page
s0429|core/conversation_framework/plugin_pages.py|python:items:method.InteractivePluginPages._scope,method.InteractivePluginPages.dispatch
s0430|apps/yichen-desktop-ui/src/platform/workbench-presentation-storage.ts|typescript:module
s0431|apps/yichen-desktop-ui/src/platform/workbench-presentation-storage.ts|typescript:literal:WORKBENCH_PRESENTATION_VERSION
s0432|core/beichen_hub/sequence_protocol/external_owner.py|python:items:class._Receipt,function._chart_source_scope,method.ExternalSequenceAdmission.dispatch,method.ExternalSequenceOwner._expire_locked,method.ExternalSequenceOwner._offer_result_locked,method.ExternalSequenceOwner._run,method.ExternalSequenceOwner._settle_chart_source_locked,method.ExternalSequenceOwner.acknowledge,method.ExternalSequenceOwner.close,method.ExternalSequenceOwner.lookup,method.ExternalSequenceOwner.submit
s0433|core/beichen_hub/data_chart_toolkit/source_registry.py|python:assignment:_EXTERNAL_LIFECYCLE_VERSION
s0434|core/beichen_hub/sequence_protocol/monitoring_owner.py|python:module
s0435|core/beichen_hub/sequence_protocol/monitoring.py|python:module
s0436|core/beichen_hub/sequence_protocol/monitoring_owner.py|python:assignment:_APPLICATION_ID
s0437|core/beichen_hub/sequence_protocol/monitoring_owner.py|python:assignment:_SCHEMA_VERSION
s0438|core/beichen_hub/sequence_protocol/monitoring.py|python:literal-field:_State.schema_version
s0439|core/beichen_hub/sequence_protocol/runtime.py|python:items:method.ProtocolRuntime._execute,method.ProtocolRuntime._mark_recovery_blocked,method.ProtocolRuntime._native_monitoring_origin,method.ProtocolRuntime._observe_monitoring_admission,method.ProtocolRuntime._observe_monitoring_terminal,method.ProtocolRuntime.resume,method.ProtocolRuntime.run,method.ProtocolRuntime.run_external,method.ProtocolRuntime.start
s0440|core/beichen_hub/sequence_protocol/invocation_journal.py|python:items:method.SQLiteProtocolInvocationJournal.read_status
s0441|core/conversation_framework/schedule_store.py|python:class:ScheduleStateStore
s0442|core/conversation_framework/schedule_contracts.py|python:items:class.ControlReceipt,class.OccurrenceRecord,class.ScheduleState
s0443|core/conversation_framework/schedule_owner.py|python:items:method.ScheduleOwner._mutate,method.ScheduleOwner._occurrence_page,method.ScheduleOwner._retained,method.ScheduleOwner.claim_due,method.ScheduleOwner.create
s0444|core/conversation_framework/schedule_archive.py|python:items:class.ScheduleArchive,function._chunk
s0445|core/conversation_framework/schedule_archive.py|python:assignment:_ARCHIVE_VERSION
s0446|core/conversation_framework/schedule_control.py|python:class:ScheduleControl
s0447|core/conversation_framework/schedule_contracts.py|python:literal-field:ScheduleState.version
s0453|apps/yichen-desktop/src-tauri/src/component_instance_persistence.rs|rust:items:fn.activation_directory,fn.activation_unsafe_entry,fn.inspiration_session_directory,fn.person_directory
s0454|apps/yichen-desktop/src-tauri/src/component_activation.rs|rust:items:fn.publish_snapshot,fn.read_snapshot,fn.replace_activation_snapshot,impl.ComponentActivation,impl.ComponentActivationSnapshot,struct.ComponentActivationEntry,struct.ComponentActivationSnapshot
s0455|apps/yichen-desktop/src-tauri/src/component_activation.rs|rust:const:ACTIVATION_SCHEMA_VERSION
s0456|apps/yichen-desktop/src-tauri/src/inspiration_owner.rs|rust:items:enum.ReportDisposition,enum.UnconfirmedReason,fn.lowercase_hex,fn.read_document,fn.valid_ack_reason,fn.valid_execution_ref,fn.valid_key,fn.validate_draft,fn.validate_result,fn.write_document,impl.InspirationSessionDocument,impl.TaskOrigin,struct.Attempt,struct.InspirationSessionDocument,struct.InstalledMapping,struct.ReportAck,struct.TaskOrigin,struct.UnconfirmedTask
s0457|apps/yichen-desktop/src-tauri/src/inspiration_owner.rs|rust:const:SESSION_SCHEMA_VERSION
s0458|apps/yichen-desktop/src-tauri/src/inspiration_owner.rs|rust:items:enum.SessionAction,fn.confirm_ack,fn.inspiration_session,fn.mutate,fn.observe_admission,fn.observe_report,fn.recover,fn.require_ack,fn.require_claim,fn.start_submit,impl.Attempt,impl.CurrentTaskOrigin,struct.CurrentTaskOrigin,struct.InspirationSessionRequest,struct.ReportObserved
s0465|core/beichen_hub/application.py|python:items:method.BeichenApplication.__init__
s0466|core/beichen_hub/sequence_protocol/managed_mcp_owner.py|python:items:class.ManagedMcpExecution,function.mcp_operation_id,method.ManagedMcpOwner._operation_directory,method.ManagedMcpOwner._persist_receipt,method.ManagedMcpOwner._replay_result,method.ManagedMcpOwner._run_operation,method.ManagedMcpOwner._write_immutable,method.ManagedMcpOwner.read_operation_receipt
s0467|core/beichen_hub/sequence_protocol/managed_mcp_admission.py|python:items:definition._EXACT_DISCOVERY_REQUIRED,definition._LEGACY_RECEIPT,definition._MAX_RECEIPT_BYTES,definition._RECEIPT_TYPE,function._attempt_paths,function._candidate,function._existing_admission,function._proves_discovery,function._read_receipt,function._receipt_path,function._validate_fixed_discovery,function._validate_stale_receipt,function.admit_candidate,function.restored_candidate_admission
s0468|core/beichen_hub/sequence_protocol/managed_mcp_server_worker.py|python:items:definition.MCP_SERVER_MANIFEST,definition.MCP_WORKER_PROTOCOL,function.run_server
s0469|core/beichen_hub/sequence_protocol/shared_mcp_broker.py|python:items:class._Lookup,class._Recovery,class._Submit,class._TaskScope,method.SharedMcpBroker._identity,method.SharedMcpBroker._lookup,method.SharedMcpBroker._run,method.SharedMcpBroker._submit,method.SharedMcpBroker._task_projection,method.SharedMcpBroker.handle
s0470|core/beichen_hub/sequence_protocol/managed_mcp_owner.py|python:items:method.ManagedMcpOwner._read_delegated_outcome
s0471|core/shared/sequence_mcp_wire.py|python:items:definition.MCP_HISTORY_FIELD,function._interactive_history_binding_valid,function._interactive_history_owner,function._interactive_recovery_digest
s0472|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost._recover_sequence_session
s0473|core/yichen_llm_workbench/v2/agent_runtime/runtime.py|python:items:method.InteractiveAgentRuntime._accept_send,method.InteractiveAgentRuntime._check_context,method.InteractiveAgentRuntime._finish,method.InteractiveAgentRuntime._item,method.InteractiveAgentRuntime._keep_public_partial,method.InteractiveAgentRuntime._record_effect,method.InteractiveAgentRuntime._state,method.InteractiveAgentRuntime._terminal_fields
s0474|core/beichen_hub/sequence_protocol/managed_mcp_server_worker.py|python:assignment:MCP_WORKER_PROTOCOL
s0475|core/beichen_hub/sequence_protocol/monitoring_owner.py|python:assignment:_LEGACY_SCHEMA_VERSION
s0476|core/beichen_hub/sequence_protocol/monitoring_control.py|python:literal-field:MonitoringSettingsRecord.schema_version
s0477|core/beichen_hub/sequence_protocol/monitoring_control.py|python:items:class.MonitoringRuleChange,class.MonitoringRules,class.MonitoringSettingsRecord,function._next_rules
s0478|core/beichen_hub/caller_access_schema.py|python:definition:SEQUENCE_CALLER_ACCESS_SCHEMA_SQL
s0479|core/beichen_hub/sequence_protocol/caller_access.py|python:module
s0480|core/beichen_hub/sequence_protocol/resources_access.py|python:class:ToolGroupObservation
s0481|core/beichen_hub/sequence_protocol/managed_skill_owner.py|python:items:method.ManagedSkillNodePort.dispatch,method.ManagedSkillOwner.observe_child,method.ManagedSkillOwner.observe_original_terminal
s0482|core/beichen_hub/sequence_protocol/shared_skill_materials.py|python:items:class._Check,class._Offer,class._Terminal,method.SharedSkillMaterials._admit_observation,method.SharedSkillMaterials._execution_key,method.SharedSkillMaterials._material_source,method.SharedSkillMaterials._monitoring_resource,method.SharedSkillMaterials._offers,method.SharedSkillMaterials._terminal,method.SharedSkillMaterials.handle
s0483|core/beichen_hub/sequence_protocol/provider_monitoring.py|python:function:project_provider_collection
s0484|core/shared/provider_observation.py|python:items:class.ModelHttpExchange,class.ModelRequestCollection,class.ModelRequestCollector,class.ModelRequestFact
s0485|core/beichen_hub/sequence_protocol/shared_mcp_broker.py|python:items:class._GroupFact,class._GroupObservation,method.SharedMcpBroker._observe_tool_group
s0486|core/yichen_llm_workbench/v2/plugins/manifest.py|python:items:class.PluginDependency,class.PluginManifest,function._seal_package,function.package_from_files,function.parse_manifest
s0487|core/conversation_framework/plugins.py|python:items:class._NativeRequirements,method.PluginConversationPort._dependency_reason,method.PluginConversationPort._page_activation_stamp,method.PluginConversationPort._page_requirements_reason,method.PluginConversationPort._prepare_upgrade,method.PluginConversationPort._turn_activation_stamp,method.PluginConversationPort._upgrade,method.PluginConversationPort._upgrade_requirements
s0488|crates/yichen-mod-store/src/lib.rs|rust:items:fn.default_repositories,fn.ensure_default_repositories,fn.replace_repositories
s0489|apps/yichen-desktop/src-tauri/src/postgres.rs|rust:items:fn.activate_workspace,fn.activate_workspace_inner
s0490|core/beichen_hub/sequence_protocol/resources_access.py|python:items:method.SequenceResourcesAccess.__init__,method.SequenceResourcesAccess._defaults,method.SequenceResourcesAccess._owned_skill_defaults,method.SequenceResourcesAccess._read_browser_groups,method.SequenceResourcesAccess.allows,method.SequenceResourcesAccess.passive_protocol_workbench_alias,method.SequenceResourcesAccess.set_flags,method.SequenceResourcesAccess.supports_workbench_group,method.SequenceResourcesAccess.workbench_edit_placement,method.SequenceResourcesAccess.workbench_edit_visibility_fence,method.SequenceResourcesAccess.workbench_group_forbidden,method.SequenceResourcesAccess.workbench_skill_read_revision
s0491|core/conversation_framework/schedule_models.py|python:items:class.BeichenScheduleSource,class.ScheduleRecord,class.WorkbenchScheduleSource,definition.ScheduleSource
s0492|core/conversation_framework/schedule_dispatch.py|python:items:definition._RECEIPT_CODES,definition._RECEIPT_IDS,function._start_digest,function.project_schedule_occurrence,method.ScheduleDispatch.__init__,method.ScheduleDispatch._observe,method.ScheduleDispatch._reconcile,method.ScheduleDispatch._record,method.ScheduleDispatch._submit,method.ScheduleDispatch.poll
s0493|core/conversation_framework/schedule_tools.py|python:items:definition._SCHEDULE_GROUP_VERSION,method._ControlBackend.execute
s0494|apps/yichen-desktop/src-tauri/src/conversation_workbench.rs|rust:items:enum.PluginSequenceDependencyKind,struct.PluginSequenceDependencyCheck
s0495|core/beichen_hub/sequence_protocol/shared_mcp_broker.py|python:items:class._PluginDependency,class._PluginResourceDependency,method.SharedMcpBroker._fixed_export_dependency,method.SharedMcpBroker._plugin_dependency,method.SharedMcpBroker._plugin_resource_dependency
s0496|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost._live_plugin_requirements,method.NativeConversationHost._plugin_channel_catalog,method.NativeConversationHost._plugin_sequence_mcp_current,method.NativeConversationHost._plugin_sequence_resource_current,method.NativeConversationHost._plugin_sequence_resource_tools
s0497|core/shared/sequence_mcp_wire.py|python:items:class._McpTaskFailure,function.task_mcp_receipt
s0498|core/shared/effect_measurements.py|python:module
s0499|core/shared/tool_package_host_wire.py|python:class:ToolPackageHostWireResult
s0500|core/shared/generated_digests.py|python:module
s0501|core/yichen_llm_workbench/v2/managed_runtime.py|python:items:method.ManagedRuntimeMaterializer.materialize
s0502|core/yichen_llm_workbench/v2/business_journal.py|python:items:class.BusinessJournal,class.RetentionProtection,class.RootJournalWriter,definition.ATTEMPT_KINDS,definition.EVENT_KINDS,definition.RETENTION,function._filename,function._write_record
s0503|core/yichen_llm_workbench/v2/task_runtime_kernel.py|python:items:method.CurrentTaskProductionKernel._activate,method.CurrentTaskProductionKernel._maintain_retention
s0504|core/yichen_llm_workbench/v2/production_config.py|python:items:definition.V2_KERNEL_DATA_DIRECTORY,function._assemble_workbench_v2_production_config
s0505|core/yichen_llm_workbench/v2/task_runtime_history.py|python:class:CurrentTaskHistoryPort
s0506|core/yichen_llm_workbench/v2/task_runtime_coordinator.py|python:items:method.CurrentTaskCoordinator._append,method.CurrentTaskCoordinator._finish,method.CurrentTaskCoordinator._reconcile_model,method.CurrentTaskCoordinator._resolve_responsibility,method.CurrentTaskCoordinator.acknowledge_terminal
s0507|core/yichen_llm_workbench/v2/task_runtime_artifacts.py|python:items:class.CurrentTaskArtifactStore,class.CurrentToolSourceMaterializer
s0508|core/yichen_llm_workbench/v2/contracts.py|python:literal-field:FinalLedgerRecord.schema_version
s0509|core/yichen_llm_workbench/v2/terminal_reports.py|python:literal-field:TerminalReportDeliveryReceipt.schema_version
s0510|core/yichen_llm_workbench/v2/contracts.py|python:class:FinalLedgerRecord
s0511|core/beichen_hub/sequence_protocol/external_owner.py|python:items:function._matches_release,function.read_fixed_release_pin,method.ExternalSequenceOwner.current_release_pin
s0512|core/beichen_hub/sequence_protocol/shared_skill_materials.py|python:items:method.SharedSkillMaterials._head,method.SharedSkillMaterials.dependency_pin
s0513|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime._handle_plugin_channel_catalog
s0514|core/yichen_llm_workbench/v2/production_host.py|python:items:method.WorkbenchV2ProductionHost.interactive_tool_descriptors
s0515|core/yichen_llm_workbench/v2/sidecar_runtime.py|python:items:method.WorkbenchV2SidecarRuntime._interactive_tool_descriptors
s0516|core/yichen_llm_workbench/v2/terminal_reports.py|python:items:function.derive_terminal_report,method.TerminalReportStore._validate_receipt_against_record
s0517|core/yichen_llm_workbench/v2/sidecar_runtime.py|python:items:method.WorkbenchV2SidecarRuntime._initialize_managed_packages
s0518|core/beichen_hub/sequence_protocol/workbench_edits.py|python:module
s0519|core/shared/sequence_edit_wire.py|python:module
s0520|crates/yichen-xingshi-runtime/src/governance.rs|rust:items:fn.with_sequence_revision_authority,struct.SequenceRevisionAuthority
s0521|apps/yichen-desktop/src-tauri/src/beichen.rs|rust:items:fn.dispatch_sequence_edit_issuer,fn.publish_sequence_edit_locked,struct.SequenceEditIssuerRequest
s0522|core/conversation_framework/sequence_edits.py|python:module
s0523|core/beichen_hub/capabilities/disclosure_directory.py|python:items:function._placement,function.project_directory,method.CapabilityDisclosureDirectory.__init__,method.CapabilityDisclosureDirectory.edit,method.CapabilityDisclosureDirectory.inspect
s0524|core/beichen_hub/sequence_protocol/managed_script_owner.py|python:items:method.ManagedScriptOwner.check_source_revision
s0525|core/beichen_hub/sequence_protocol/workbench_edit_capability.py|python:class:WorkbenchEditGrantProvider
s0526|apps/yichen-desktop/src-tauri/src/sequence_workbench_transport.rs|rust:impl:NativeSequenceEditBroker
s0527|core/conversation_framework/owner.py|python:items:method.ConversationFramework._branch_data,method.ConversationFramework._branch_source,method.ConversationFramework._continuation_owner,method.ConversationFramework._continuation_stamp,method.ConversationFramework._new_binding,method.ConversationFramework._project_operation_receipt,method.ConversationFramework._publish_approval_request,method.ConversationFramework._publish_session,method.ConversationFramework._read_event_fields,method.ConversationFramework._receipt,method.ConversationFramework._runtime_event,method.ConversationFramework.read_events
s0528|apps/yichen-desktop/src-tauri/src/beichen_settings.rs|rust:items:fn.beichen_settings_sequence_edit,fn.sequence_edit_renderer
s0529|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime._handle_sequence_edit_settings,method.SidecarApplicationRuntime._handle_workbench_sequence_edit
s0530|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost.dispatch
s0531|core/beichen_hub/sequence_protocol/workbench_protocol_edits.py|python:module
s0532|core/beichen_hub/sequence_protocol/repo_install.py|python:items:function._verify,function.validate_native_definition_only
s0533|core/beichen_hub/sequence_protocol/monitoring_control.py|python:items:class.CallerFlagsChange,function.native_monitoring_snapshot
s0534|apps/yichen-desktop/src-tauri/src/beichen_settings.rs|rust:items:enum.SequenceCallerField,enum.SequenceMonitoringRequest,fn.beichen_settings_sequence_monitoring
s0535|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost._effect_policy
s0536|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime._handle_sequence_monitoring_settings
s0537|core/beichen_hub/sequence_protocol/standard_skill.py|python:items:class.StandardSkill,function._parse_graph,function.read_standard_skill
s0538|core/beichen_hub/sequence_protocol/standard_skill_package.py|python:items:function.from_standard_skill_archive,function.owned_skill_digest,function.owned_skill_tree,function.read_owned_standard_skill
s0539|apps/yichen-desktop/src-tauri/src/workbench_tools.rs|rust:items:fn.submit_prepared_task,fn.task_submit
s0540|apps/yichen-desktop/src-tauri/src/beichen_workbench_delivery.rs|rust:items:fn.check_prepared_skill_scope,fn.save_prepared_submission,fn.sequence_skill_scope,struct.BeichenTaskSkillScope
s0541|apps/yichen-desktop/src-tauri/src/sequence_workbench_transport.rs|rust:items:fn.check_beichen_task_skill_identity,fn.dispatch_workbench_skill,fn.register_workbench_sequence_route,fn.skill_dispatch
s0542|apps/yichen-desktop/src-tauri/src/llm_workbench.rs|rust:items:fn.beichen_task_request,fn.prepared_beichen_task_skill_identity
s0543|apps/yichen-desktop/src-tauri/src/beichen.rs|rust:items:fn.check_workbench_task_skill_scope,fn.resolve_workbench_sequence_port,fn.workbench_catalog_sequence_port,fn.workbench_sequence_port
s0544|core/shared/sequence_skill_wire.py|python:items:class.BeichenTaskSkillScope,class.OfficialSkillMaterialPin
s0545|core/yichen_llm_workbench/v2/sidecar_runtime.py|python:items:method.WorkbenchV2SidecarRuntime._dispatch_task_with_managed_inputs,method.WorkbenchV2SidecarRuntime._handle_beichen_task,method.WorkbenchV2SidecarRuntime._handle_scoped_task
s0546|core/yichen_llm_workbench/v2/task_runtime_coordinator.py|python:items:method.CurrentTaskCoordinator._children,method.CurrentTaskCoordinator._model,method.CurrentTaskCoordinator._run_body,method.CurrentTaskCoordinator.admit
s0547|core/yichen_llm_workbench/v2/sequence_skill_transport.py|python:items:class.BeichenTaskSkillAccess,class.SkillChildMaterial,function.parse_offers,function.read_dispatched_skill
s0548|core/beichen_hub/sequence_protocol/resource_frontend.py|python:items:method.NativeSequenceResources._visibility,method.NativeSequenceResources._workbench_official_skill_materials
s0549|core/beichen_hub/sequence_protocol/official_skills.py|python:items:function.read_official_skill
s0550|core/yichen_llm_workbench/v2/task_runtime_kernel.py|python:items:method.CurrentTaskProductionKernel._build_spec,method.CurrentTaskProductionKernel.build_current_child_spec,method.CurrentTaskProductionKernel.build_current_task_spec
s0551|core/yichen_llm_workbench/v2/task_runtime_protocol.py|python:items:function.accept_current_proposal
s0552|core/yichen_llm_workbench/v2/task_runtime_ports.py|python:items:method.CurrentTaskPortService.dispatch
s0553|apps/yichen-desktop/src-tauri/src/component_llm_workbench.rs|rust:items:enum.InspirationAssetObservation,fn.admission_proves_no_worker,fn.authorized_inspiration_delivery,fn.component_asset_job,fn.component_llm_workbench_task_submit_with_private_blocking,fn.execution_for_asset_job,fn.inspiration_asset_observation,fn.inspiration_submit_receipt,fn.inspiration_task_admission,fn.inspiration_task_submit,fn.reconcile_uncertain_component_admission,fn.reserve_inspiration_asset_binding,fn.resolve_component_assets,fn.retain_component_task_assets,fn.start_scoped_terminal_reconciler,fn.submit_proves_known_rejection,fn.valid_original_task_ref,struct.InspirationSubmission,struct.InspirationTaskAdmission,struct.InspirationTaskSubmit
s0554|apps/yichen-desktop/src-tauri/src/llm_workbench.rs|rust:items:fn.capture_native_session,fn.component_task_request_for_session,fn.component_task_status_request,fn.inspiration_task_request
s0555|crates/yichen-resource/src/storage/structure_tasks.rs|rust:items:fn.begin_resource_structure_task_dispatch,fn.pending_resource_structure_reports
s0556|crates/yichen-resource/src/storage.rs|rust:items:fn.stage_index_batch,fn.stage_index_batches,struct.StageIndexBatchesRequest
s0557|core/beichen_hub/state_store/connector_ingress.py|python:items:method.SQLiteConnectorIngressRepository.append
s0558|core/llm_core/search_channels.py|python:literal-field:_SearchCatalog.schema_version
s0559|core/conversation_framework/compaction_preference.py|python:class:CompactionPreference
s0560|core/yichen_llm_workbench/v2/child_model_notes.py|python:module
s0561|core/yichen_llm_workbench/v2/child_model_notes.py|python:literal-field:_NotesDocument.schema_version
s0562|core/yichen_llm_workbench/v2/agent_runtime/context.py|python:items:definition.DEFAULT_COMPACTION_RETAIN_PERCENT,definition.DEFAULT_INTERACTIVE_OUTPUT_TOKENS,function.valid_compaction_retain_percent,function.valid_interactive_output_tokens
s0563|core/yichen_llm_workbench/v2/config.py|python:items:class.StrictConfigModel,function._fsync_directory,function.atomic_write_json,function.path_lock,function.read_json_object,function.validate_json_value
s0564|core/yichen_llm_workbench/v2/store/store.py|python:items:class._PinnedDirectoryAuthority,class._PinnedRegularFileAuthority,function._read_pinned_regular_file,function._write_pinned_regular_file,function._write_pinned_regular_file_with_identity
s0565|core/conversation_framework/wire.py|python:items:class.StrictModel,definition.MAX_PROJECT_DIRECTORIES
s0566|core/conversation_framework/owner.py|python:items:method.ConversationFramework._finish_project_directory_revocations,method.ConversationFramework._update_project_directories
s0567|apps/yichen-maintenance/src/builtin_models.rs|rust:items:definition.CARRIED,definition.CATALOG,fn.bind_catalog,fn.decode_catalog,fn.detached_member,fn.legacy_files,fn.optional_installed_member,fn.read_catalog,fn.root_member,fn.stable_relative,fn.stock_path,fn.stock_path_or_alias,struct.Catalog,struct.ModelFile
s0568|apps/yichen-maintenance/src/builtin_models/preservation.rs|rust:module
s0569|architecture/windows_builtin_model_assets.json|json:document
s0570|apps/yichen-maintenance/src/manifest/local_020_to_021.rs|rust:items:fn.classify_bound_pair,fn.require_reviewed_pair,fn.reserves,fn.same_owner_data_contract,fn.support_digest,fn.validate_archived_source
s0571|apps/yichen-maintenance/src/builtin_model_download.rs|rust:module
s0572|crates/yichen-runtime/src/model_assets.rs|rust:module
s0573|apps/yichen-desktop/src-tauri/src/beichen.rs|rust:items:fn.furnace_model_asset_root,fn.model_asset_root_present,fn.start_normal_core
s0574|crates/yichen-beichen-sidecar/src/process.rs|rust:items:fn.model_asset_comparison_path,fn.model_asset_roots_overlap,fn.normalize_model_asset_root,fn.with_model_asset_root,fn.with_ocr_runtime_root
s0575|core/beichen_hub/sidecar.py|python:items:method.SidecarRoots.with_model_asset_root,method.SidecarRoots.with_ocr_runtime_root
s0576|core/beichen_hub/application.py|python:items:method.BeichenApplication._prepare_ocr_owner,method.BeichenApplication.ocr_channel_rows
s0577|core/llm_core/llm_manager.py|python:items:method.LLMManager._create_adapter
s0578|core/llm_core/local_deploy/speech.py|python:items:method.LocalSpeechAdapter.__init__
s0579|core/beichen_hub/sidecar.py|python:items:function._run_supervised_stdio,function.main
s0580|apps/yichen-maintenance/src/manifest.rs|rust:items:fn.validate_program_directories,fn.verify_fresh_install,fn.verify_installed_program_for_update
s0581|crates/yichen-file-native/src/windows/directory_move.rs|rust:fn:move_child_write_through
s0582|core/llm_core/local_deploy/sovits_worker.py|python:function:load_engine
s0583|core/llm_core/ocr/furnace.py|python:items:class.FurnaceOcrAdapter,class.FurnaceOcrOwner
s0584|core/llm_core/ocr/registry.py|python:class:WorkbenchOcrRegistry
s0585|core/llm_core/ocr/credentials.py|python:items:class.OcrContentCredentialStore,function._atomic_write_json
s0586|core/llm_core/ocr/credentials.py|python:literal-field:OcrContentCredential.schema_version
s0587|crates/yichen-file-native/src/windows.rs|rust:fn:rename_file_handle
s0588|core/conversation_framework/original_outputs.py|python:items:class.OriginalOutputs,class._Output,class._Pending,function._key,function._linked,function._scope
s0589|core/conversation_framework/plugin_directories.py|python:items:method.PluginDataDirectories.__init__,method.PluginDataDirectories._directory,method.PluginDataDirectories._workspace,method.PluginDataDirectories.provision_pending
s0590|core/beichen_hub/agent/config.py|python:items:assignment.MAX_MODEL_OUTPUT_TOKENS,class.AgentConfig,class.AgentConfigStore
s0591|apps/yichen-desktop/src-tauri/src/component_blank.rs|rust:items:const.MAX,fn.digest,fn.file_name,fn.id_for,fn.publish,fn.reserved,fn.valid_name,impl.Declarations,struct.Declarations
s0592|core/beichen_hub/sequence_protocol/project_navigation_owner.py|python:items:class._Archive,class._Current,class._Mutation,class._Packet,class._Receipt,class._Register,class._Withdraw,function._op,function._registration,function._source,method.ProjectNavigationOwner._decline,method.ProjectNavigationOwner._matches,method.ProjectNavigationOwner._outcome,method.ProjectNavigationOwner._record,method.ProjectNavigationOwner.dispatch
s0593|core/beichen_hub/sequence_protocol/project_file_reader.py|python:function:_project_material
s0594|core/beichen_hub/sequence_protocol/project_plugin_navigation.py|python:function:prepare_project_plugin_navigation
s0595|core/shared/project_navigation_wire.py|python:items:class.ProjectPluginAbsence,class.ProjectPluginNoEffect,class.ProjectPluginRegistration,class.ProjectPluginWithdrawal,class._Proof
s0596|core/conversation_framework/project_archive.py|python:items:function.checked_file,function.import_receipt,function.new_file,method.ProjectArchive.__init__,method.ProjectArchive.dispatch,method.ProjectArchive.finish_staged,method.ProjectArchive.install,method.ProjectArchive.trees
s0597|core/conversation_framework/project_archive_material.py|python:items:function._draft_bytes,function.capture,function.imported_skill,function.retire_draft,function.validate
s0598|core/conversation_framework/project_plugin_lifecycle.py|python:items:class.ProjectPluginLifecycle,class._Begin,class._Check,class._Complete,class._NoEffect,function._request
s0599|core/conversation_framework/project_archive_chats.py|python:module
s0600|core/conversation_framework/project_archive_codec.py|python:module
s0601|core/yichen_llm_workbench/v2/conversations/history.py|python:function:_signature
s0602|core/conversation_framework/storage.py|python:items:function.canonical,function.digest
s0603|core/conversation_framework/owner.py|python:items:method.ConversationFramework._allow_logical_session_create,method.ConversationFramework._finish_deletion,method.ConversationFramework._logical_session_removes_project,method.ConversationFramework._mutate,method.ConversationFramework._prepare_delete,method.ConversationFramework._prepare_project_plugin,method.ConversationFramework._record_mutation,method.ConversationFramework._replay
s0604|core/conversation_framework/engineering_files.py|python:items:function._open_leaf,function._stat_kind,function.pinned_root,method.ProjectFiles._create,method.ProjectFiles._create_using,method.ProjectFiles._read
s0605|core/conversation_framework/wire.py|python:items:class.ProjectDelete,class.ProjectMutation,class.ProjectPluginConvert,class.ProjectPluginCreate,class.ProjectPluginDelete,class.ProjectPluginDetails,class.ProjectPluginMetadataUpdate,class.ProjectPluginPrepare,class.ProjectPluginReceiptLookup,class.ProjectPluginRelease,class.ProjectPluginUpdate,function.parse_mutation
s0606|core/conversation_framework/session_branch.py|python:module
s0607|apps/yichen-maintenance/src/dependencies/windows_powershell.rs|rust:module
s0608|architecture/windows_powershell_runtime.json|json:document
s0609|apps/yichen-desktop/src-tauri/src/diagnostics/support_export.rs|rust:items:fn.project_desktop,fn.shareable_row
s0617|core/openai_wire.py|python:definition:ASSISTANT_MESSAGE_PHASES
s0618|core/yichen_llm_workbench/v2/agent_runtime/context.py|python:items:method.ContextLimits.context_metadata
s0627|core/shared/windows_mxc_installation.py|python:items:function.application_data_root,function.default_command_workspace_root,function.windows_known_folder,function.windows_local_appdata,method.MxcHost.__init__,method.MxcHost.discover
s0628|core/conversation_framework/engineering_mxc.py|python:function:managed_workspace_parent
s0629|core/conversation_framework/engineering_files.py|python:items:function._write_bytes,method.ProjectFiles._create,method.ProjectFiles._create_using,method.ProjectFiles._read,method.ProjectFiles._updated,method.ProjectFiles.edit
s0630|core/conversation_framework/control_drafts.py|python:module
s0631|core/conversation_framework/plugin_environment.py|python:module
s0632|apps/yichen-desktop/src-tauri/src/private_composer.rs|rust:module
s0633|apps/yichen-maintenance/src/manifest/local_021_to_022.rs|rust:items:fn.admits,fn.affected_items,fn.classify_bound_pair,fn.classify_review,fn.format_uses_changed_source,fn.leaf_uses_changed_source,fn.parse,fn.require_reviewed_pair,fn.reserves,fn.same_database_contract,fn.support_digest,fn.validate_archived_source,struct.Review,struct.ReviewedItem
s0634|core/beichen_hub/maintenance_inspect.py|python:items:function._has_identity_material,function._inside,function._inspect_local_021_to_022,function._optional_directory,function._read_bounded,function._read_identity_catalog,function._unlinked_metadata,function.inspect_data,function.main
s0635|core/beichen_hub/sequence_protocol/managed_mcp_owner.py|python:items:method.ManagedMcpOwner.admit_candidate,method.ManagedMcpOwner.candidate_admission_receipt,method.ManagedMcpOwner.resolve
s0636|core/beichen_hub/capabilities/tool_package_author.py|python:items:method.ToolPackageAuthor.register
s0637|core/conversation_framework/project_plugin_pages.py|python:items:function._load,function._location,function._save,function._scope,function._scope_ready,function.validate_archive_pages
s0638|core/shared/project_bound_skill_wire.py|python:module
s0639|core/conversation_framework/project_bound_skills.py|python:items:function._path,function._prepare,function._read,function.capture_archive_skills,function.install_archive_skills
s0640|core/beichen_hub/sequence_protocol/project_bound_skills.py|python:items:function._read_project_file,method.ProjectBoundSkills._stage,method.ProjectBoundSkills.snapshot
s0641|core/shared/note_preferences.py|python:items:class.NoteDefault,class.NoteFormatPreference,function._unique_object
s0642|core/beichen_hub/capabilities/notes.py|python:items:class._NoteHandler,function._hold_parent,function._native_confirmation,function._preference_scope,method.NoteCapabilityProvider.__init__,method.NoteCapabilityProvider._read_preference,method.NoteCapabilityProvider._write_preference,method.NoteCapabilityProvider.execute,method.NoteCapabilityProvider.load
s0643|core/conversation_framework/note_tools.py|python:items:function._user_workspace,function.execute_notes,function.plan_notes,function.policy_notes,function.workbench_note_preferences
s0644|apps/yichen-desktop-ui/src/modules/conversation/interactive-branch-picker.tsx|typescript:items:branchNavigation,branchSessionKey,pointKey
s0645|apps/yichen-desktop/src-tauri/src/resource_index_worker.rs|rust:items:fn.dispatch_host,fn.matches_host_route,fn.open_or_create_directory,fn.require_current,fn.start
s0646|core/resource_database/index.py|python:items:class.DatabaseIndex,definition._SCHEMA,function._visible_error,function.index_key_digest
s0647|core/resource_database/db_collections.py|python:items:class.DatabaseCollections,function._identity
s0648|core/resource_database/settings.py|python:module
s0649|core/resource_database/desktop_worker.py|python:items:class.DesktopDatabaseWorker,class.DesktopWorkbenchPort,function._serve
s0650|core/resource_database/local_material.py|python:class:KnowledgeMaterialReader
s0651|core/resource_database/db_materials.py|python:module
s0652|core/resource_database/db_ocr.py|python:items:class.DbOcrError,class.WorkbenchPageOcr,definition.RECOVER_OPERATION
s0653|core/resource_database/db_slice.py|python:module
s0654|core/resource_database/db_slice_tool.py|python:class:SliceWorksheet
s0655|core/resource_database/storage.py|python:module
s0656|apps/yichen-desktop/src-tauri/src/resource_index_sources/publication.rs|rust:module
s0657|apps/yichen-desktop/src-tauri/src/resource_index_sources/files.rs|rust:items:fn.child,fn.copy,fn.read_bytes,fn.resolve,fn.root_dir,impl.Copies
s0658|core/resource_knowledge/tasks.py|python:items:function._atomic_json,method.TaskBook.__init__,method.TaskBook._load_marks,method.TaskBook._load_write_observations,method.TaskBook._save_marks,method.TaskBook.begin_mutation,method.TaskBook.finish,method.TaskBook.learned,method.TaskBook.note_unconfirmed_mutation,method.TaskBook.recent,method.TaskBook.settle_mutation
s0659|core/resource_knowledge/workspace.py|python:items:method.KnowledgeWorkspaceOwner.__init__,method.KnowledgeWorkspaceOwner._workspace,method.KnowledgeWorkspaceOwner.dispatch
s0660|core/resource_knowledge/settings.py|python:module
s0661|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime.start
s0662|crates/yichen-resource/src/database_index_authority.rs|rust:items:fn.commit_resource_database_index_with_admission,fn.database_index_relative_paths,fn.is_direct_managed_file,fn.read_database_document_at,fn.read_resource_database_published_document
s0663|crates/yichen-contracts/src/resource_database_index.rs|rust:const:RESOURCE_DATABASE_DOCUMENT_SCHEMA_VERSION
s0664|crates/yichen-contracts/src/resource_database_index.rs|rust:const:RESOURCE_DATABASE_INDEX_SECTION_SCHEMA_VERSION
s0665|crates/yichen-contracts/src/resource_database_index.rs|rust:items:impl.ResourceDatabaseDocument,impl.ResourceDatabaseIndexSection,struct.ResourceDatabaseArtifactBinding,struct.ResourceDatabaseDocument,struct.ResourceDatabaseIndexSection
s0666|core/resource_database/task_receipt.py|python:module
s0667|core/beichen_hub/capabilities/engineering/config.py|python:class:EngineeringConfig
s0668|core/yichen_llm_workbench/v2/business_journal.py|python:assignment:TOOL_IMAGE_RECEIPT_SCHEMA
s0669|core/yichen_llm_workbench/v2/business_journal.py|python:items:definition._TOOL_IMAGE_RECEIPT_SUFFIX,function._validate_tool_image_receipt
s0670|core/beichen_hub/conv_original_cache.py|python:items:class.ConversationOriginalCache,definition._SCHEMA
s0671|core/beichen_hub/historical_attachments.py|python:items:class.HistoricalAttachments,function._kind,function._not_transient
s0672|core/yichen_llm_workbench/v2/conversations/history.py|python:assignment:HISTORY_EVENT_VERSIONS
s0673|core/conversation_framework/session_history.py|python:items:method.SessionHistory.state
s0674|core/yichen_llm_workbench/v2/business_journal.py|python:assignment:BUSINESS_EVENT_SCHEMA
s0675|core/beichen_hub/sequence_protocol/skill_resources.py|python:items:class.SkillResourceReader,function.read_standard_resource
s0676|core/yichen_llm_workbench/v2/runtime_instances.py|python:items:definition._PASSIVE_HISTORY_DIRECTORIES,function._cleanup_managed_transactions,function._isolate_old_kernel,function.begin_clean_runtime_instance
s0677|crates/yichen-resource/src/storage.rs|rust:items:fn.finalize_invalid_credential_resolution,fn.parse_invalid_credential_resolution_receipt,fn.validate_invalid_credential_catalog_runtime
s0678|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost._read_event_fields,method.NativeConversationHost._runtime_event
s0679|core/conversation_framework/citations.py|python:items:class.ConversationCitations,definition.PRIVATE_CITATIONS,function._closed_sources,function._final_text,function._open_evidence,function._public_target
s0680|core/shared/official_cli_agents.py|python:items:definition._VENDORS,function._default_settings,function._setting,function._vendor,method.OfficialCliAgents.__init__,method.OfficialCliAgents._read,method.OfficialCliAgents.enabled_options,method.OfficialCliAgents.save
s0681|core/shared/official_cli_agents.py|python:items:function._local_path,method.OfficialCliAgents.__init__,method.OfficialCliAgents._profile,method.OfficialCliAgents._profile_base,method.OfficialCliAgents.for_native_owner
s0682|core/shared/official_cli_agents.py|python:items:function._agent_argv,method.OfficialCliAgents._environment,method.OfficialCliAgents.launch_login
s0683|core/beichen_hub/native_frontend.py|python:items:method.NativePseudoFrontend.__init__,method.NativePseudoFrontend._handle_get,method.NativePseudoFrontend._handle_post,method.NativePseudoFrontend._require_official_cli_settings
s0684|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime.handle_furnace_private
s0685|core/beichen_hub/furnace_private.py|python:items:method.FurnacePrivateOwner._cli_options
s0686|core/beichen_hub/capabilities/external_cli.py|python:items:method.ExternalCliProvider.__init__,method.ExternalCliProvider.service
s0687|core/shared/windows_mxc_paths.py|python:function:comparison_path
s0688|core/beichen_hub/conversation_history.py|python:items:method.ConversationHistoryStore._native_citable_message,method.ConversationHistoryStore.native_public_citations,method.ConversationHistoryStore.record_native_public_citations
s0689|core/beichen_hub/conversation_citations.py|python:module
s0690|core/beichen_hub/public_web.py|python:module
s0691|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime._conversation_steps
s0692|core/beichen_hub/sidecar_application.py|python:items:method.SidecarApplicationRuntime._handle_native_conversation_session
s0693|core/beichen_hub/state_store/tool_execution_repository.py|python:items:method.SQLiteToolExecutionRepository._decode_binding,method.SQLiteToolExecutionRepository._decode_delivery_receipt,method.SQLiteToolExecutionRepository._decode_request,method.SQLiteToolExecutionRepository._decode_result,method.SQLiteToolExecutionRepository.delivered_public_web_results
s0694|apps/yichen-desktop/src-tauri/src/browser_service/public_read.rs|rust:items:fn.beichen_conversation_citations,fn.checked_projection,fn.session_citations
s0695|core/yichen_llm_workbench/v2/agent_runtime/argument_diagnostics.py|python:module
s0696|core/yichen_llm_workbench/v2/agent_runtime/ledger.py|python:items:function._detail,function._number,function.usage_fact
s0697|core/conversation_framework/project_archive_complete.py|python:items:function._resume_before_register,function.complete_skills,function.intent,function.prior_import
s0698|core/conversation_framework/project_bound_skills.py|python:items:class.SkillNotStaged,function._install,function.verify_archive_inputs
s0699|core/beichen_hub/contracts/schedule.py|python:items:class.ScheduleRegisteredAuthority,class.ScheduledTask
s0700|core/beichen_hub/scheduling/repository.py|python:items:method.SQLiteScheduleRepository._decode_task,method.SQLiteScheduleRepository._encode_task,method.SQLiteScheduleRepository.cancel,method.SQLiteScheduleRepository.update
s0701|core/conversation_framework/owner.py|python:items:method.ConversationFramework._finish_approval_locked,method.ConversationFramework._resolve_beichen_approval
s0702|core/conversation_framework/beichen_control.py|python:items:function._decision_receipt,function._progress
s0703|core/beichen_hub/state_store/run_repository.py|python:items:method.SQLiteRunRepository._decode_record,method.SQLiteRunRepository._encode_record,method.SQLiteRunRepository._register_interaction,method.SQLiteRunRepository._replace_state,method.SQLiteRunRepository.find_admitted_conversation_event
s0704|core/beichen_hub/run_repository.py|python:items:class.RunRecord,function.is_native_default_run
s0705|core/beichen_hub/state_store/response_outbox.py|python:items:method.SQLiteResponseOutboxRepository._decode_response,method.SQLiteResponseOutboxRepository._enqueue_in_transaction,method.SQLiteResponseOutboxRepository._prepared_delivery,method.SQLiteResponseOutboxRepository.checkpoint_framework_publication,method.SQLiteResponseOutboxRepository.claim,method.SQLiteResponseOutboxRepository.save_preparation
s0706|core/beichen_hub/contracts/interaction.py|python:module
s0707|core/beichen_hub/contracts/event.py|python:items:class.InteractionResponsePayload
s0708|core/beichen_hub/contracts/run.py|python:items:class.PendingInteraction
s0709|core/beichen_hub/contracts/response.py|python:items:class.ResponseInputRequestItem
s0710|core/beichen_hub/contracts/agent.py|python:items:class.AgentApprovedToolFollowup,class.AgentPendingConfirmation,class.AgentPendingInput,class.AgentPendingModelConfirmation,class.AgentSession
s0711|core/beichen_hub/state_store/agent_session_repository.py|python:items:method.SQLiteAgentSessionRepository._decode,method.SQLiteAgentSessionRepository._insert,method.SQLiteAgentSessionRepository._update
s0712|core/llm_core/llm_manager.py|python:items:method.LLMManager.publish,method.RouteSnapshot.interaction_binding
s0713|core/beichen_hub/processor.py|python:items:method.RunModelSnapshot.interaction_binding
s0714|core/beichen_hub/coordinator.py|python:items:method.RunCoordinator._transition_current,method.RunCoordinator.admitted_model_snapshot
s0715|core/beichen_hub/conversation_context.py|python:items:function.conversation_source_event,function.native_dialogue_scope,function.native_history_event,method.ConversationContext._native_attachments
s0716|core/beichen_hub/connectors/onebot_server.py|python:items:method.OneBotReverseWebSocketServer._interaction_response_event,method.OneBotReverseWebSocketServer._restore_delivered_interactions,method.OneBotReverseWebSocketServer._valid_interactions
s0717|core/beichen_hub/information_control/adapters.py|python:items:method.LegacyInboundEventAdapter._content
s0718|apps/yichen-maintenance/src/manifest/local_023_to_024.rs|rust:items:fn.admits,fn.classify_bound_pair,fn.classify_review,fn.exact_source,fn.only_reviewed_database_advances,fn.parse,fn.reserves,fn.support_digest,fn.targets,fn.validate_archived_source,struct.Review,struct.ReviewedItem
s0719|apps/yichen-maintenance/src/main.rs|rust:items:fn.require_platform,fn.run,fn.run_entry
s0720|core/beichen_hub/contracts/outbound.py|python:items:class.OutboundIntent,class.OutboundSendRequest,definition.OutboundMentionTarget,function._single_mention_target,function.outbound_text_digest,function.validate_outbound_mention_route
s0721|core/beichen_hub/state_store/outbound.py|python:items:method.SQLiteOutboundIntentRepository._decode,method.SQLiteOutboundIntentRepository._encode_intent,method.SQLiteOutboundIntentRepository._request_hash,method.SQLiteOutboundIntentRepository._updated,method.SQLiteOutboundIntentRepository._write_transition,method.SQLiteOutboundIntentRepository.prepare,method.SQLiteOutboundIntentRepository.recover_incomplete,method.SQLiteOutboundIntentRepository.transition
s0722|core/beichen_hub/delivery.py|python:items:function._framework_checkpoint_preparation
s0723|core/beichen_hub/framework_channel.py|python:items:function._guest_media_part_fits,function._guest_publication_parts,function._media_text_chunks,function._outbound_text_parts,function._outbox_response_parts,function._part_id,function._response_parts,function._text_parts,method.FrameworkChannelService._settle_intent,method.FrameworkChannelService.claim,method.FrameworkChannelService.handle,method.FrameworkChannelService.history,method.FrameworkChannelService.settle
s0724|apps/yichen-desktop/src-tauri/src/guest_framework_relay.rs|rust:items:fn.guest_part_publication_id,fn.relay_peer,struct.GuestFrameworkDelivery
s0725|apps/yichen-desktop/src-tauri/src/guest_framework_media.rs|rust:items:fn.legacy_publish,fn.publication_text,fn.publish,fn.receipt,fn.supported
s0726|crates/yichen-contracts/src/conversation_guest_media.rs|rust:items:fn.part_id,fn.valid_batch_part,impl.ConversationGuestPublicationPartId,struct.ConversationGuestPublicationPartId
s0727|core/conversation_framework/design_document_store.py|python:class:DesignDocumentStore
s0728|core/conversation_framework/design_document_store.py|python:assignment:_APPLICATION_ID
s0729|core/conversation_framework/design_document_store.py|python:assignment:_VERSION
s0730|core/conversation_framework/design_documents.py|python:items:class.DesignSession,class.DesignSessionCreate,method.DesignDocuments._anchor,method.DesignDocuments._create,method.DesignDocuments._create_session,method.DesignDocuments._design_markers,method.DesignDocuments._list_sessions,method.DesignDocuments._owned,method.DesignDocuments.allows_session_create,method.DesignDocuments.contains
s0731|core/conversation_framework/design_documents.py|python:items:class.DesignCreateFile,class.DesignDocuments,class.DesignFileInfo,class.DesignMaterialRead,class.DesignMaterialTarget,class.DesignPage,class.DesignWritePages,class._DesignKey,class._WriteResult,function._file,function._file_info,function._file_title,function._files,function._owner_key,function._pages,function._text,function._window,function._wire_size,function._write_token,function.design_tool_arguments
s0732|core/conversation_framework/native_host.py|python:items:method.NativeConversationHost._allow_logical_session_create,method.NativeConversationHost._execute_design_tool,method.NativeConversationHost._local_host_command_context,method.NativeConversationHost._native_request,method.NativeConversationHost._read_design_template,method.NativeConversationHost._session_allowed,method.NativeConversationHost.invocation,method.NativeConversationHost.is_private_design
s0733|apps/yichen-desktop/src-tauri/src/llm_workbench.rs|rust:fn:activate_person_for_startup
s0734|core/resource_database/db_ocr_document.py|python:module
s0735|apps/yichen-desktop/src-tauri/src/resource_index_ocr.rs|rust:items:fn.check_snapshot,fn.checked_page,fn.image_path,fn.local_ocr_enabled,fn.original_snapshot,fn.page_for_request,impl.OcrAuthority,struct.Admission
s0736|apps/yichen-desktop/src-tauri/src/resource_index_slice_tasks.rs|rust:module
s0737|core/resource_database/db_material_pdf.py|python:module
s0738|core/conversation_framework/design_settings.py|python:module
s0739|core/conversation_framework/design_materials.py|python:module
s0740|apps/yichen-maintenance/src/updates/network.rs|rust:module
s0741|crates/yichen-files/src/local_save/windows.rs|rust:module
s0742|crates/yichen-notebook/src/receipt_storage.rs|rust:module
s0743|crates/yichen-notebook/src/migration.rs|rust:module
s0744|apps/yichen-desktop/src-tauri/src/notebook/backup.rs|rust:module
s0745|apps/yichen-desktop/src-tauri/src/notebook.rs|rust:fn:inspect_local
s0746|crates/yichen-file-native/src/windows/private_copy_directory.rs|rust:module
s0747|apps/yichen-maintenance/src/transaction/setup_recovery.rs|rust:module
s0748|apps/yichen-maintenance/src/manifest/local_026.rs|rust:items:fn.admits,fn.classify_bound_pair,fn.notebook_only,fn.proof,fn.source,fn.support_digest,fn.targets,fn.validate_archived_source,struct.Policy,struct.Review,struct.Source
s0749|apps/yichen-maintenance/src/automatic_backup/windows/manual.rs|rust:module
s0750|apps/yichen-maintenance/src/upgrade_backups.rs|rust:module
s0751|apps/yichen-desktop/src-tauri/src/desktop_update/backups.rs|rust:module
s0752|apps/yichen-maintenance/src/transaction.rs|rust:items:fn.inspect_catalog_inventory,fn.ordinary_data_backup,fn.prior_backup_retirement,fn.prior_backup_retirement_status,fn.retains_deferred_owner_backup,fn.validate_journal_binding,fn.validate_journal_location,fn.verify_catalog_recovery
s0753|apps/yichen-desktop/src-tauri/src/desktop_update.rs|rust:items:enum.UpdateOperation,fn.desktop_update,fn.exact_context,fn.owner_session,fn.verify_caller
s0754|apps/yichen-maintenance/src/cold.rs|rust:items:impl.DataWriterLease,struct.DataWriterLease
s0755|crates/yichen-webview-native/src/save_dialog.rs|rust:items:fn.confirm_backup_removal,fn.for_window,fn.owner,fn.show
s0756|apps/yichen-desktop/src-tauri/src/auth.rs|rust:items:fn.authenticated_interconnect_scope,fn.enter_interconnect_commit,fn.interconnect_scope,fn.revoke_for_logout,fn.session_matches_interconnect_scope
s0757|apps/yichen-maintenance/src/manifest.rs|rust:fn:verify_inventory_observed
s0758|apps/yichen-desktop/src-tauri/src/standard_tasks.rs|rust:items:fn.require_local_owner_surface,fn.require_local_owner_webview
s0759|apps/yichen-desktop/src-tauri/src/ipc_caller.rs|rust:fn:is_main_renderer"""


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
    grants = next(leaf["format_descriptor"] for owner in catalog["owners"]
        if owner["owner"] == "yichen.conversation_framework" for leaf in owner["leaves"]
        if leaf["leaf_id"] == "project-directory-grants")
    _catalog_require(grants["read_versions"] == grants["write_versions"] == [1],
        "directory grant identity records require the inline V1 reader and writer")
    design = next(leaf["format_descriptor"] for owner in catalog["owners"]
        if owner["owner"] == "yichen.conversation_framework" for leaf in owner["leaves"]
        if leaf["leaf_id"] == "design-documents")
    _catalog_require({field["name"]: (field["descriptor"]["read_versions"], field["descriptor"]["write_versions"])
        for field in design["fields"]} == {
            "sqlite_application_id": ([0x59434444], [0x59434444]), "sqlite_user_version": ([1], [1]),
        }, "private design documents require the exact SQLite application ID and V1 owner codec")
    versioned_leaves = {
        ("yichen.conversation_framework", "directory-and-permissions"): [1, 2],
        ("yichen.conversation_framework", "history-and-queue"): [1, 2],
        ("yichen.llm_workbench", "business-history"): [1],
        ("yichen.llm_workbench", "business-history-tool-images"): [2],
        ("yichen.runtime", "installer-backup-removal"): [1],
    }
    for owner in catalog["owners"]:
        for leaf in owner["leaves"]:
            versions = versioned_leaves.get((owner["owner"], leaf["leaf_id"]))
            if versions is not None:
                descriptor = leaf["format_descriptor"]
                _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == versions,
                    f"{leaf['leaf_id']} must retain its exact versioned owner contract")
    published = next(leaf["format_descriptor"] for owner in catalog["owners"] if owner["owner"] == "yichen.resource"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "database-published-artifacts")
    network = next(leaf["format_descriptor"] for owner in catalog["owners"] if owner["owner"] == "yichen.interconnect"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "network-settings-and-journal")
    for field in network["fields"]:
        descriptor = field["descriptor"]
        _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == [1, 2],
            "Interconnect network settings and journal must retain V1 and scoped V2")
    pending = next(leaf["format_descriptor"] for owner in catalog["owners"] if owner["owner"] == "yichen.interconnect"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "pending-intents")
    # Group intents share the A/B envelope and can be carried forward in V3/V4.
    # V1 is available to local intents; a fresh remote binding starts at V2.
    _catalog_require({field["name"]: (field["descriptor"]["read_versions"], field["descriptor"]["write_versions"])
        for field in pending["fields"]} == {"group": ([2, 3, 4], [2, 3, 4]), "intent": ([1, 2, 3, 4], [1, 2, 3, 4])},
        "Personal conversation pending intents must retain their exact A/B envelope versions")
    for field in published["fields"]:
        if field["name"] in {"database", "ycr_section"}:
            descriptor = field["descriptor"]
            _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == [1],
                "The portable resource database must retain its exact V1 document and YCR section contract")
    visual = {leaf["leaf_id"]: leaf["format_descriptor"] for owner in catalog["owners"]
        if owner["owner"] == "yichen.visual_preferences" for leaf in owner["leaves"]}
    _catalog_require(visual["visual-global"]["read_versions"] == [5, 6]
        and visual["visual-global"]["write_versions"] == [6]
        and next(binding for binding in catalog["source_bindings"] if binding["source_id"] == "s0371").get("value") == 6,
        "Global appearance must read V5/V6 and write the audited V6 format")
    _catalog_require(visual["visual-instance"]["read_versions"] == visual["visual-instance"]["write_versions"] == [2],
        "Instance appearance retains V2 independently of the global palette migration")
    logs = {(owner["owner"], leaf["leaf_id"]): leaf["format_descriptor"] for owner in catalog["owners"]
        for leaf in owner["leaves"] if owner["owner"] in {"beichen.evidence", "yichen.diagnostics"}}
    evidence = {field["name"]: field["descriptor"] for field in logs["beichen.evidence", "system-events"]["fields"]}
    host = logs["yichen.diagnostics", "support-log"]
    _catalog_require(evidence["legacy"] == {"kind": "unversioned_codec"}
        and evidence["support"]["read_versions"] == evidence["support"]["write_versions"] == [2]
        and host["read_versions"] == host["write_versions"] == [1],
        "support logs require exact diagnostic formats without reinterpreting the legacy journal")
    protocol_monitor = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.sequence"
                            for leaf in owner["leaves"] if leaf["leaf_id"] == "protocol-monitoring")
    _catalog_require({field["name"]: (field["descriptor"]["read_versions"], field["descriptor"]["write_versions"])
        for field in protocol_monitor["format_descriptor"]["fields"]} == {
            "payload_schema": ([2], [2]), "rules_schema": ([1], [1]),
            "sqlite_application_id": ([0x4251504D], [0x4251504D]), "sqlite_user_version": ([1, 2], [2]),
        },
        "Sequence protocol monitoring must not claim additional readable or writable formats")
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
    # The two audited codecs share backup-inventory.json, not separate files.
    inventory_formats = {field["name"]: field["descriptor"] for field in backup_formats["inventory"]["fields"]}
    scoped_inventory = inventory_formats["scoped_envelope"]
    _catalog_require(inventory_formats["legacy"] == {"kind": "unversioned_codec"}
        and scoped_inventory["read_versions"] == scoped_inventory["write_versions"] == [2],
        "Automatic inventory must retain legacy Full reads and the exact scoped V2 envelope")
    external_inventory = next(field["descriptor"] for field in runtime_formats["maintenance-backup-material"]["fields"]
                              if field["name"] == "inventory")
    external_formats = {field["name"]: field["descriptor"] for field in external_inventory["fields"]}
    _catalog_require(external_formats["legacy"] == {"kind": "unversioned_codec"}
        and external_formats["scoped_envelope"]["read_versions"] == external_formats["scoped_envelope"]["write_versions"] == [3],
        "External backup retains Full reads and only admits the separately scoped V3 envelope")
    recovery_point = backup_formats["recovery_point"]
    _catalog_require(recovery_point["read_versions"] == recovery_point["write_versions"] == [2],
        "Automatic Data-only Program reference must remain independently versioned V2")
    local_setup = {field["name"]: field["descriptor"] for field in runtime_formats["local-024-setup-recovery"]["fields"]}
    for descriptor in (backup_formats["local_024_binding"], local_setup["control"]):
        _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == [1],
            "Local 0.2.4 Setup binding and cold-recovery controls must remain V1")
    model_move = backup_formats["builtin_model_move"]
    _catalog_require(model_move["read_versions"] == model_move["write_versions"] == [1],
        "The optional NTFS model-move plan in the recovery point must retain its separate V1 contract")
    ocr_credentials = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.ocr"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "managed-credentials")["format_descriptor"]
    credential = next(field["descriptor"] for field in ocr_credentials["fields"] if field["name"] == "credential")
    _catalog_require(credential["read_versions"] == credential["write_versions"] == [3],
        "Furnace OCR must keep its derived credentials on the existing exact V3 codec")
    retirement = {field["name"]: field["descriptor"] for field in backup_formats["retirement"]["fields"]}
    for field, version in (("candidate_identity", 2), ("intent", 2), ("result", 1)):
        descriptor = retirement[field]
        _catalog_require(descriptor["read_versions"] == descriptor["write_versions"] == [version],
            f"Retirement must preserve the exact bound control version: {field}")
    repair_journal = next(field["descriptor"] for field in runtime_formats["repair-material"]["fields"]
                          if field["name"] == "journal")
    _catalog_require(repair_journal["read_versions"] == repair_journal["write_versions"] == [1],
        "Same-build repair must preserve the exact private V1 journal")
    for leaf in ("installer-backup", "maintenance-backup-material"):
        recovery = next(field["descriptor"] for field in runtime_formats[leaf]["fields"]
                        if field["name"] == "p17_recovery")
        control = next(field["descriptor"] for field in recovery["fields"] if field["name"] == "control")
        _catalog_require(control["read_versions"] == control["write_versions"] == [1],
            f"P17 linked recovery controls must retain their independent V1 format: {leaf}")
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
        "sqlite": ([1, 2, 3], [3]),
        "operation-result/chunk_manifest": ([1], [1]),
        "pre-v3/owner": ([1, 2], [1, 2]),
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
    search = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.settings"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "search-channels")["format_descriptor"]
    _catalog_require(search["read_versions"] == search["write_versions"] == ["1.0", "2.0"],
        "Canonical search reads both formats; only legacy mutations may still write 1.0")
    documents = next(leaf for owner in catalog["owners"] if owner["owner"] == "beichen.documents"
        for leaf in owner["leaves"] if leaf["leaf_id"] == "ordinary-text")
    _catalog_require(documents["format_descriptor"] == {"kind": "external_format",
        "name": "UTF-8 ordinary text; optional BOM and preserved newlines; no versioned container"},
        "Personal documents are external text bytes, not an instance-owned versioned container")


if __name__ == "__main__":
    raise SystemExit(main())
