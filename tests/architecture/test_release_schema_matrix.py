from __future__ import annotations

import ast
import importlib.util
import json
from pathlib import Path
import subprocess
import sys

import pytest


ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "check_release_schema_matrix", ROOT / "tools/architecture/check_release_schema_matrix.py"
)
assert SPEC is not None and SPEC.loader is not None
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)
PERSISTENT_VERSIONS = {
    (family["owner"], family["engine"], family["schema_name"]): family["target_version"]
    for family in json.loads(CHECKER.SIDECAR_MATRIX_PATH.read_text(encoding="utf-8"))["families"]
}


def test_release_schema_matrix_covers_every_workspace_migration() -> None:
    result = subprocess.run(
        [sys.executable, "tools/architecture/check_release_schema_matrix.py"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr or result.stdout
    assert f"Release schema matrix passed for {len(CHECKER.MODULE_SOURCES)} workspace modules." in result.stdout
    assert "Sidecar schema matrix passed for exact persistent SQLite/JSON/chunked-file owners." in result.stdout
    assert "Persistent owner catalog passed" in result.stdout
    assert len(PERSISTENT_VERSIONS) == 9


@pytest.mark.parametrize("mutation", [
    "missing", "missing_families", "empty", "duplicate", "unknown_owner", "engine", "schema_name",
    "stale", "ahead", "boolean_version", "boolean_schema", "matrix_version", "unknown_field", "family_field", "array",
    "missing_pixel", "pixel_ahead", "pixel_stale", "reordered",
])
def test_independent_sidecar_schema_matrix_refuses_missing_unknown_or_changed_contracts(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], mutation: str,
) -> None:
    matrix = json.loads(CHECKER.SIDECAR_MATRIX_PATH.read_text(encoding="utf-8"))
    family = matrix["families"][0]
    if mutation == "missing_families":
        del matrix["families"]
    elif mutation == "empty":
        matrix["families"] = []
    elif mutation == "duplicate":
        matrix["families"].append(dict(family))
    elif mutation == "unknown_owner":
        family["owner"] = "other.runtime_state"
    elif mutation == "engine":
        family["engine"] = "postgresql"
    elif mutation == "schema_name":
        family["schema_name"] = "other"
    elif mutation in ("stale", "ahead"):
        family["target_version"] += -1 if mutation == "stale" else 1
    elif mutation == "boolean_version":
        family["target_version"] = True
    elif mutation == "boolean_schema":
        matrix["schema_version"] = True
    elif mutation == "matrix_version":
        matrix["schema_version"] = 3
    elif mutation == "unknown_field":
        matrix["other"] = True
    elif mutation == "family_field":
        family["other"] = True
    elif mutation == "array":
        matrix = []
    elif mutation == "missing_pixel":
        matrix["families"] = [entry for entry in matrix["families"] if entry["owner"] != "yichen.personal_pixel_room"]
    elif mutation in ("pixel_ahead", "pixel_stale"):
        next(entry for entry in matrix["families"] if entry["owner"] == "yichen.personal_pixel_room")["target_version"] += 1 if mutation == "pixel_ahead" else -1
    elif mutation == "reordered":
        matrix["families"].reverse()
    path = tmp_path / "sidecar.json"
    if mutation != "missing":
        path.write_text(json.dumps(matrix), encoding="utf-8")
    monkeypatch.setattr(CHECKER, "SIDECAR_MATRIX_PATH", path)
    monkeypatch.setattr(CHECKER, "current_persistent_schema_versions", lambda: PERSISTENT_VERSIONS)
    monkeypatch.setattr(CHECKER, "persistent_catalog_failures", lambda: [])
    assert CHECKER.main() == 1
    assert "sidecar schema" in capsys.readouterr().err


@pytest.mark.parametrize("owner", [key[0] for key in PERSISTENT_VERSIONS if key[0] not in {
    "beichen.runtime_state", "yichen.personal_pixel_room",
}])
@pytest.mark.parametrize("mutation", ["missing", "future", "boolean"])
def test_each_new_persistent_owner_is_mandatory_and_bound_to_its_real_version(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, owner: str, mutation: str,
) -> None:
    matrix = json.loads(CHECKER.SIDECAR_MATRIX_PATH.read_text(encoding="utf-8"))
    if mutation == "missing":
        matrix["families"] = [entry for entry in matrix["families"] if entry["owner"] != owner]
    else:
        family = next(entry for entry in matrix["families"] if entry["owner"] == owner)
        family["target_version"] = True if mutation == "boolean" else family["target_version"] + 1
    path = tmp_path / "persistent.json"
    path.write_text(json.dumps(matrix), encoding="utf-8")
    monkeypatch.setattr(CHECKER, "SIDECAR_MATRIX_PATH", path)
    monkeypatch.setattr(CHECKER, "current_persistent_schema_versions", lambda: PERSISTENT_VERSIONS)
    assert CHECKER.sidecar_schema_failures()


@pytest.mark.parametrize("source, expected", [
    ("export const STATE_VERSION = 1;", 1),
    ('// const STATE_VERSION = 99;\nconst sample = "const STATE_VERSION = 98;";\nexport const STATE_VERSION = 1;', 1),
    ("const STATE_VERSION = 1 + 1;", None),
    ("const STATE_VERSION = true;", None),
    ("const STATE_VERSION = 0;", None),
    ("const STATE_VERSION = 4294967296;", None),
    ("let STATE_VERSION = 1;", None),
    ("const STATE_VERSION = 1, another = 2;", None),
    ("const STATE_VERSION = 1; function nested() { const STATE_VERSION = 1; }", None),
    ("function nested() { const STATE_VERSION = 1; }", None),
    ('const sample = "const STATE_VERSION = 1;";', None),
])
def test_typescript_version_uses_one_actual_module_const_without_executing_source(
    tmp_path: Path, source: str, expected: int | None,
) -> None:
    path = tmp_path / "state.ts"
    path.write_text(source, encoding="utf-8")
    if expected is None:
        with pytest.raises(ValueError):
            CHECKER.current_typescript_schema_version(path, "STATE_VERSION")
    else:
        assert CHECKER.current_typescript_schema_version(path, "STATE_VERSION") == expected


@pytest.mark.parametrize("source, expected", [
    ("pub const STORE_VERSION:u16=1;", 1),
    ('/* const STORE_VERSION:u16=2; */ const TEXT:&str="const STORE_VERSION:u16=3;"; pub const STORE_VERSION:u16=1;', 1),
    ("const STORE_VERSION:u16=65536;", None),
    ("const STORE_VERSION:u32=1;", None),
    ("const STORE_VERSION:u16=true;", None),
    ("fn nested(){ const STORE_VERSION:u16=1; }", None),
])
def test_small_native_persistent_versions_match_the_actual_scalar_contract(
    tmp_path: Path, source: str, expected: int | None,
) -> None:
    path = tmp_path / "store.rs"
    path.write_text(source, encoding="utf-8")
    if expected is None:
        with pytest.raises(ValueError):
            CHECKER.current_rust_schema_version(path, "STORE_VERSION", "u16")
    else:
        assert CHECKER.current_rust_schema_version(path, "STORE_VERSION", "u16") == expected


def test_rust_snapshot_skips_nested_test_module_without_truncating_production(tmp_path: Path) -> None:
    path = tmp_path / "store.rs"
    source = 'mod platform { const SCRIPT: &str = r#"} #[cfg(test)] mod tests {"#; TESTS } enum Owner { One }'
    selector = "rust:enum:Owner"
    path.write_text(source.replace("TESTS", ""), encoding="utf-8")
    expected = CHECKER.source_snapshot(path, selector)
    path.write_text(source.replace("TESTS", "#[cfg(test)] mod tests { enum Owner { Fake } }"), encoding="utf-8")
    assert CHECKER.source_snapshot(path, selector) == expected
    path.write_text(path.read_text(encoding="utf-8").replace("One", "Two"), encoding="utf-8")
    assert CHECKER.source_snapshot(path, selector) != expected


@pytest.mark.parametrize("source, expected", [
    ("RUNTIME_STATE_SCHEMA_VERSION = 29\n", 29),
    ("RUNTIME_STATE_SCHEMA_VERSION: int = 29\n", 29),
    ("# RUNTIME_STATE_SCHEMA_VERSION = 999\nexample = 'RUNTIME_STATE_SCHEMA_VERSION = 998'\nRUNTIME_STATE_SCHEMA_VERSION = 29\n", 29),
    ("RUNTIME_STATE_SCHEMA_VERSION = 28 + 1\n", None),
    ("RUNTIME_STATE_SCHEMA_VERSION = True\n", None),
    ("RUNTIME_STATE_SCHEMA_VERSION = 0\n", None),
    ("RUNTIME_STATE_SCHEMA_VERSION = 29\nRUNTIME_STATE_SCHEMA_VERSION = 30\n", None),
    ("RUNTIME_STATE_SCHEMA_VERSION = 29\nRUNTIME_STATE_SCHEMA_VERSION += 1\n", None),
    ("def example():\n    RUNTIME_STATE_SCHEMA_VERSION = 29\n", None),
])
def test_sidecar_schema_source_uses_one_actual_literal_without_importing_the_runtime(
    tmp_path: Path, source: str, expected: int | None,
) -> None:
    path = tmp_path / "schema.py"
    path.write_text(source, encoding="utf-8")
    if expected is None:
        with pytest.raises(ValueError):
            CHECKER.current_sidecar_schema_version(path)
    else:
        assert CHECKER.current_sidecar_schema_version(path) == expected


@pytest.mark.parametrize("source, expected", [
    ("pub(crate) const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=6;", 6),
    ('// const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=99;\nconst EXAMPLE:&str="const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=99;";\npub(crate) const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=6;', 6),
    ("const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=5+1;", None),
    ("const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=0;", None),
    ("const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u64=6;", None),
    ("const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=6; const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=7;", None),
    ("fn example(){ const PERSONAL_PIXEL_ROOM_SCHEMA_VERSION:u32=6; }", None),
])
def test_personal_pixel_sqlite_schema_uses_its_actual_owner_literal(
    tmp_path: Path, source: str, expected: int | None,
) -> None:
    path = tmp_path / "pixel.rs"
    path.write_text(source, encoding="utf-8")
    if expected is None:
        with pytest.raises(ValueError):
            CHECKER.current_personal_pixel_schema_version(path)
    else:
        assert CHECKER.current_personal_pixel_schema_version(path) == expected


@pytest.mark.parametrize("mutation", ["stale", "missing_localfiles", "missing_migration", "duplicate", "boolean"])
def test_release_schema_matrix_refuses_stale_missing_or_invalid_owners(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str], mutation: str
) -> None:
    matrix = json.loads((ROOT / "architecture/release_schema_matrix.json").read_text(encoding="utf-8"))
    modules = matrix["database_scopes"]["workspace"]["modules"]
    if mutation == "stale":
        next(entry for entry in modules if entry["module"] == "yichen.planning")["target_version"] = 6
    elif mutation.startswith("missing_"):
        missing = "yichen.localfiles" if mutation == "missing_localfiles" else "yichen.xingshi.migration"
        modules[:] = [entry for entry in modules if entry["module"] != missing]
    elif mutation == "duplicate":
        modules.append(dict(modules[0]))
    else:
        next(entry for entry in modules if entry["module"] == "yichen.jobs")["target_version"] = True
    path = tmp_path / "matrix.json"
    path.write_text(json.dumps(matrix), encoding="utf-8")
    monkeypatch.setattr(CHECKER, "MATRIX_PATH", path)
    monkeypatch.setattr(CHECKER, "current_persistent_schema_versions", lambda: PERSISTENT_VERSIONS)
    monkeypatch.setattr(CHECKER, "persistent_catalog_failures", lambda: [])
    assert CHECKER.main() == 1
    assert "FAIL:" in capsys.readouterr().err


def _owner_source(versions: list[int], historical: list[int] | None = None) -> str:
    definitions = ",".join(f'MigrationDefinition::new({version}, "current sql")?' for version in versions)
    suffix = ""
    if historical is not None:
        legacy = ",".join(f'MigrationDefinition::new({version}, "historical sql")?' for version in historical)
        suffix = f".and_then(|set| set.with_compatible_applied_definitions(vec![{legacy}]))"
    return (
        'fn owned_migration_set() { MigrationSet::new(MigrationModuleId::new("test.owner")?, '
        f"vec![{definitions}]){suffix}.map_err(invalid) }}"
    )


@pytest.mark.parametrize("versions", [[1, 3], [1, 2, 2], [2, 1], [1, 3, 2], []])
@pytest.mark.parametrize("historical", [None, [1]])
def test_release_schema_matrix_rejects_noncontiguous_owned_migrations(
    tmp_path: Path, versions: list[int], historical: list[int] | None
) -> None:
    source = tmp_path / "owner.rs"
    # The explicit compatibility declaration cannot repair an invalid current sequence.
    source.write_text(_owner_source(versions, historical), encoding="utf-8")
    message = "must be contiguous" if historical is None or versions else "invalid historical"
    with pytest.raises(RuntimeError, match=message):
        CHECKER.current_migration_version(source, "test.owner")


@pytest.mark.parametrize("historical", [None, [], [2]])
def test_release_schema_matrix_counts_only_current_set(tmp_path: Path, historical: list[int] | None) -> None:
    source = tmp_path / "owner.rs"
    source.write_text(_owner_source([1, 2], historical), encoding="utf-8")
    assert CHECKER.current_migration_version(source, "test.owner") == 2


def test_release_schema_matrix_resolves_local_bindings_in_vector_order(tmp_path: Path) -> None:
    source = tmp_path / "owner.rs"
    text = '''fn migrations() {
        let module = MigrationModuleId::new("test.owner").map_err(invalid)?;
        let second = MigrationDefinition::new(2, include_str!("two.sql")).map_err(invalid)?;
        let first = MigrationDefinition::new(1, "sql").map_err(|_| invalid())?;
        MigrationSet::new(module, vec![first, second]).map_err(invalid)
    }'''
    source.write_text(text, encoding="utf-8")
    assert CHECKER.current_migration_version(source, "test.owner") == 2
    source.write_text(text.replace("vec![first, second]", "vec![second, first]"), encoding="utf-8")
    with pytest.raises(RuntimeError, match="must be contiguous"):
        CHECKER.current_migration_version(source, "test.owner")


def test_release_schema_matrix_preserves_existing_apply_hook_set(tmp_path: Path) -> None:
    source = tmp_path / "owner.rs"
    text = _owner_source([1, 2]).replace(
        ".map_err(invalid)",
        '? .with_apply_hooks(vec![MigrationApplyHook::new(2, "before sql")?'
        '.with_completion_sql("after sql")?])',
    )
    source.write_text(text, encoding="utf-8")
    assert CHECKER.current_migration_version(source, "test.owner") == 2


@pytest.mark.parametrize("bindings", [
    '{ let first = MigrationDefinition::new(1, "sql")?; }',
    'let first = MigrationDefinition::new(1, "sql")?; let first = first;',
])
def test_release_schema_matrix_rejects_inaccessible_or_shadowed_bindings(tmp_path: Path, bindings: str) -> None:
    source = tmp_path / "owner.rs"
    text = _owner_source([1]).replace(
        "MigrationSet::new", bindings + " MigrationSet::new"
    ).replace('MigrationDefinition::new(1, "current sql")?', "first")
    source.write_text(text, encoding="utf-8")
    with pytest.raises(RuntimeError, match="could not locate owned migration set"):
        CHECKER.current_migration_version(source, "test.owner")


@pytest.mark.parametrize("mutation", [
    "no_set", "wrong_module", "two_sets", "unclosed_vec", "unclosed_string", "unknown_current",
    "unregistered_legacy", "wrong_compatibility_method", "wrong_compatibility_receiver",
    "future_legacy", "duplicate_legacy", "unsupported_version", "nonliteral_vec", "missing_binding",
])
def test_release_schema_matrix_fails_closed_on_unlocatable_or_invalid_sets(tmp_path: Path, mutation: str) -> None:
    text = _owner_source([1, 2], [2])
    replacements = {
        "no_set": ("MigrationSet::new", "OtherSet::new"),
        "wrong_module": ('"test.owner"', '"other.owner"'),
        "two_sets": ("fn owned_migration_set()", _owner_source([1]) + "\nfn owned_migration_set()"),
        "unclosed_vec": ("vec![", "vec![["),
        "unclosed_string": ('"current sql"', '"current sql'),
        "unknown_current": ('MigrationDefinition::new(1, "current sql")?', "unknown_definition"),
        "unregistered_legacy": (".and_then(|set| set.with_compatible_applied_definitions(vec![MigrationDefinition::new(2, \"historical sql\")?]))", ""),
        "wrong_compatibility_method": ("with_compatible_applied_definitions", "with_definitions"),
        "wrong_compatibility_receiver": ("|set| set.", "|set| other."),
        "future_legacy": ('MigrationDefinition::new(2, "historical sql")?', 'MigrationDefinition::new(3, "historical sql")?'),
        "duplicate_legacy": ('MigrationDefinition::new(2, "historical sql")?', 'MigrationDefinition::new(2, "historical sql")?, MigrationDefinition::new(2, "old sql")?'),
        "unsupported_version": ('MigrationDefinition::new(1, "current sql")?', 'MigrationDefinition::new(VERSION, "current sql")?'),
        "nonliteral_vec": ('vec![MigrationDefinition::new(1, "current sql")?,MigrationDefinition::new(2, "current sql")?]', "current_definitions()"),
        "missing_binding": ('MigrationModuleId::new("test.owner")?', "module"),
    }
    old, new = replacements[mutation]
    assert old in text
    text = text.replace(old, new)
    if mutation == "unregistered_legacy":
        text = text.replace("MigrationSet::new", 'let legacy = MigrationDefinition::new(2, "old sql")?; MigrationSet::new')
    source = tmp_path / "owner.rs"
    source.write_text(text, encoding="utf-8")
    with pytest.raises(RuntimeError, match="could not locate owned migration set"):
        CHECKER.current_migration_version(source, "test.owner")


def test_release_schema_matrix_ignores_strings_comments_and_test_definitions(tmp_path: Path) -> None:
    source = tmp_path / "owner.rs"
    text = '''const SQL: &str = r##"MigrationSet::new( MigrationDefinition::new(99, [ )"##;
    // MigrationDefinition::new(98, "sql")
    /* outer /* MigrationDefinition::new(97, "sql") */ comment */
    ''' + _owner_source([1, 2], [2]) + '''
#[cfg(test)]
mod tests { MigrationDefinition::new(96, "sql"); }
'''
    source.write_text(text, encoding="utf-8")
    assert CHECKER.current_migration_version(source, "test.owner") == 2


def test_candidate_checks_owner_versions_before_build_or_staging() -> None:
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    preflight = builder.index('tools/architecture/check_release_schema_matrix.py')
    assert preflight < builder.index("& npm.cmd run frontend:build")
    assert preflight < builder.index("& cargo build")
    assert 'throw "Release owner schema matrix preflight failed"' in builder


def _catalog() -> dict:
    return json.loads(CHECKER.PERSISTENT_CATALOG_PATH.read_text(encoding="utf-8"))


def _leaf(catalog: dict, owner: str, identifier: str) -> dict:
    return next(leaf for entry in catalog["owners"] if entry["owner"] == owner
                for leaf in entry["leaves"] if leaf["leaf_id"] == identifier)


def test_plugin_environment_catalog_pins_bounded_unversioned_preferences_not_execution() -> None:
    from core.conversation_framework.plugin_environment import _Ledger

    catalog = CHECKER.validate_persistent_catalog(_catalog())
    CHECKER.validate_catalog_coverage(catalog)
    leaf = _leaf(catalog, "yichen.conversation_framework", "plugin-environments")
    assert leaf["format_descriptor"] == {"kind": "unversioned_codec"}
    assert leaf["writer_bindings"] == leaf["reader_bindings"] == leaf["codec_bindings"] == ["s0631"]
    assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
    assert leaf["admission_status"] == "same_contract_only"
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0631")
    assert CHECKER.source_snapshot(ROOT / binding["path"], binding["selector"]) == {"sha256": binding["sha256"]}
    schema = _Ledger.model_json_schema()
    assert set(schema["properties"]) == {"installs"}
    assert schema["properties"]["installs"]["maxProperties"] == 64
    state = schema["$defs"]["_State"]["properties"]
    assert set(state) == {"revision", "mode", "review"}
    assert state["mode"]["enum"] == ["sandbox_only", "sandbox_with_host_review"]
    assert state["review"]["enum"] == ["pending", "declined", "noted"]


def test_persistent_catalog_keeps_versions_types_nested_codecs_and_uncomposed_exclusion() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog, reference=catalog)
    CHECKER.validate_catalog_coverage(catalog)
    transaction = _leaf(catalog, "yichen.llm_workbench", "transactions")["format_descriptor"]
    assert transaction["read_versions"] == transaction["write_versions"] == ["2.0", "2.1"]
    assert _leaf(catalog, "beichen.memes", "catalog-and-json")["format_descriptor"] == {
        "kind": "tuple", "fields": [
            {"name": "database", "descriptor": {"kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0303"]}},
            {"name": "json", "descriptor": {"kind": "unversioned_codec"}},
        ],
    }
    reader = _leaf(catalog, "yichen.research_reader", "state")["format_descriptor"]
    assert reader["read_versions"] == reader["write_versions"] == [3]
    submitted = _leaf(catalog, "yichen.transfer", "submitted-media")["format_descriptor"]
    assert submitted["read_versions"] == [1, 2, 3] and submitted["write_versions"] == [2, 3]
    assert submitted["source_bindings"] == ["s0073", "s0075", "s0235", "s0258"]
    typed = {source["source_id"]: source.get("value") for source in catalog["source_bindings"]}
    assert typed["s0075"] == 1 and typed["s0235"] == 2 and typed["s0258"] == 3
    inactive = _leaf(catalog, "beichen.settings", "vision")
    assert inactive["admission_status"] == "not_composed" and inactive["root_binding"]["root_id"] == "OWNER_INJECTED"
    assert all(leaf["probe_binding"]["runtime_status"] == "not_runtime_verified" for owner in catalog["owners"] for leaf in owner["leaves"])


@pytest.mark.parametrize("mutation", ["missing_originals", "missing_plugin_workspace", "unbound_hub_agent_codec",
                                      "missing_blank_declaration", "staging_as_declaration"])
def test_022_catalog_rejects_missing_production_writers_and_codecs(mutation: str) -> None:
    catalog = _catalog()
    if mutation == "unbound_hub_agent_codec":
        hub = _leaf(catalog, "beichen.settings", "hub")
        hub["codec_bindings"].remove("s0590")
    elif mutation == "missing_blank_declaration":
        owner = next(row for row in catalog["owners"] if row["owner"] == "yichen.component_instance")
        owner["leaves"].remove(_leaf(catalog, owner["owner"], "blank-declarations"))
    elif mutation == "staging_as_declaration":
        _leaf(catalog, "yichen.component_instance", "blank-staging")["preservation"] = "authoritative"
    else:
        owner = next(row for row in catalog["owners"] if row["owner"] == "yichen.conversation_framework")
        missing = "original-output-references" if mutation == "missing_originals" else "plugin-workspaces"
        owner["leaves"].remove(_leaf(catalog, owner["owner"], missing))
    with pytest.raises(ValueError, match="incomplete audited owner/leaf/root/codec footprint"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("mutation", ["wildcard", "overlap", "no_rollback_journal", "future_reader", "future_writer",
                                      "writer_alias", "missing_native_producer"])
def test_sequence_monitoring_catalog_refuses_unreviewed_ownership_or_formats(mutation: str) -> None:
    catalog = _catalog()
    original = _leaf(catalog, "beichen.sequence", "invocation-journal")
    monitor = _leaf(catalog, "beichen.sequence", "protocol-monitoring")
    original_paths, monitor_paths = [leaf["root_binding"]["paths"] for leaf in (original, monitor)]
    if mutation == "wildcard":
        original_paths[:] = ["runtime_state/beichen_hub/{file}"]
    elif mutation == "overlap":
        original_paths.extend(monitor_paths)
        original_paths.sort()
    elif mutation == "no_rollback_journal":
        monitor_paths.pop()
    elif mutation == "writer_alias":
        monitor["writer_bindings"].insert(0, "s0067")
    elif mutation == "missing_native_producer":
        monitor["writer_bindings"].remove("s0485")
        catalog["source_bindings"] = [row for row in catalog["source_bindings"] if row["source_id"] != "s0485"]
    else:
        payload = monitor["format_descriptor"]["fields"][0]["descriptor"]
        payload["read_versions"].append(3)
        if mutation == "future_writer":
            payload["write_versions"].append(3)
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="audited owner/leaf|additional readable or writable formats"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("identifier", ["mcp-registrations", "mcp-attempts"])
def test_historical_plugin_mcp_retains_decoder_but_has_no_new_writer(identifier: str) -> None:
    catalog = _catalog()
    leaf = _leaf(catalog, "yichen.conversation_framework", identifier)
    assert leaf["preservation"] == "historical_readonly" and not leaf["writer_bindings"]
    assert leaf["reader_bindings"] and leaf["codec_bindings"]
    leaf["writer_bindings"] = leaf["reader_bindings"].copy()
    with pytest.raises(ValueError, match="audited owner/leaf"):
        CHECKER.validate_catalog_coverage(CHECKER.validate_persistent_catalog(catalog))


def test_meme_catalog_fingerprint_includes_extracted_sql_columns(tmp_path: Path) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0071")
    assert "definition._ITEM_COLUMNS_SQL" in binding["selector"]
    original = (ROOT / binding["path"]).read_text(encoding="utf-8")
    changed = original.replace("category_id TEXT REFERENCES categories(id)", "category_id TEXT NOT NULL REFERENCES categories(id)")
    assert changed != original
    fixture = tmp_path / "service.py"
    fixture.write_text(changed, encoding="utf-8")
    assert CHECKER.source_snapshot(fixture, binding["selector"])["sha256"] != binding["sha256"]


def test_reconciled_baseline_registers_current_reader_and_real_file_owners() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog, reference=catalog)
    CHECKER.validate_catalog_coverage(catalog)
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    assert sources["s0159"]["value"] == sources["s0266"]["value"] == 3
    assert {sources[identifier]["value"] for identifier in ("s0268", "s0269", "s0271")} == {1}
    reader = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.research_reader")
    assert [leaf["leaf_id"] for leaf in reader["leaves"]] == [
        "correction-reference", "correction-source-projection", "prepared-source", "question-answer-task-drafts",
        "reading-package", "reading-session", "saved-reading-session", "state", "task-baseline", "task-history",
        "task-owner", "task-target",
    ]
    for identifier, namespace in (("task-target", "reading-task"), ("task-baseline", "reading-base"),
                                  ("task-history", "reading-history")):
        leaf = _leaf(catalog, "yichen.research_reader", identifier)
        assert leaf["root_binding"]["paths"] == [
            f"component-user-data/yichen.research_reader/instances/i-{{instance_digest}}/{namespace}-{{id}}/{{file}}"]
        assert "leaf:yichen.component_user_data/document-container" in leaf["dependencies"]
    saved = _leaf(catalog, "yichen.research_reader", "saved-reading-session")
    assert saved["parent"] is None and saved["scope_binding"] == "person"
    assert saved["root_binding"] == {
        "root_id": "RESOURCE_DATA", "paths": ["{filename}"], "construction_sources": ["s0004", "s0274"]}
    assert saved["dependencies"] == ["leaf:yichen.resource_save/ordinary-files"]
    finalization = _leaf(catalog, "yichen.component_user_data", "caller-handoff-finalization")
    assert finalization["parent"] == "local-raw-files" and finalization["preservation"] == "pending_responsibility"
    assert finalization["root_binding"]["paths"] == [
        "component-user-data/{component}/{file}/handoff-finalization/{id}.json"]
    assert "s0275" in finalization["codec_bindings"] and "s0076" not in finalization["codec_bindings"]
    temporary = _leaf(catalog, "yichen.component_user_data", "atomic-replacement")
    assert "component-user-data/{component}/{file}/__yichen_write_{id}.tmp" in temporary["root_binding"]["paths"]
    assert "component-user-data/{component}/{file}/__yichen_backup_{id}.tmp" in temporary["root_binding"]["paths"]
    assert "fn.atomic_replace_in_root_with_publish" in sources["s0151"]["selector"]
    assert "fn.publish_component_user_data_file" in sources["s0151"]["selector"]
    assert "impl.MemberComponentDataScope" in sources["s0152"]["selector"]
    assert sources["s0163"]["selector"] == "typescript:module"
    assert sources["s0279"]["path"] == "apps/yichen-desktop/src-tauri/src/component_user_data_gc.rs"
    assert len(CHECKER.CATALOG_NAMESPACE_PATHS) == 3
    assert all(leaf["probe_binding"]["runtime_status"] == "not_runtime_verified" for leaf in reader["leaves"])
    assert CHECKER.sidecar_schema_failures() == []
    assert CHECKER.persistent_catalog_failures() == []


def test_reader_image_baseline_closes_only_the_existing_state_and_saved_session_codecs() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    expected = {
        "s0299": ("components/system/yichen.research_reader/frontend/delivered-images.ts", "typescript:module"),
        "s0300": ("apps/yichen-desktop-ui/src/components/component-standard-tools/task-image.ts", "typescript:declaration:inspectComponentTaskPng"),
        "s0301": ("apps/yichen-desktop-ui/src/tools/standard-tools/task-image-contract.ts", "typescript:declaration:MAX_COMPONENT_TASK_IMAGE_BYTES"),
        "s0302": ("components/system/yichen.research_reader/frontend/limits.ts", "typescript:declaration:MAX_PACKAGE_BYTES"),
    }
    # validate_catalog_coverage already compares the exact full source set;
    # this assertion isolates the image-specific sources and their ownership.
    assert {identifier: (sources[identifier]["path"], sources[identifier]["selector"]) for identifier in expected} == expected
    assert all("value" not in sources[identifier] for identifier in expected)
    assert sources["s0237"]["path"] == "apps/yichen-desktop-ui/src/tools/office/contracts/models.ts"
    assert sources["s0239"]["path"] == "apps/yichen-desktop-ui/src/tools/office/host/raster-assets.ts"
    closure = {"s0237", "s0239", "s0299", "s0300", "s0301", "s0302"}
    state = _leaf(catalog, "yichen.research_reader", "state")
    saved = _leaf(catalog, "yichen.research_reader", "saved-reading-session")
    state_sources = "s0158,s0160,s0161,s0162,s0163,s0219,s0220,s0221,s0222,s0223,s0224,s0225,s0237,s0239,s0265,s0272,s0299,s0300,s0301,s0302".split(",")
    saved_readers = "s0158,s0160,s0161,s0162,s0219,s0220,s0221,s0222,s0223,s0237,s0239,s0274,s0299,s0300,s0301,s0302".split(",")
    saved_writers = "s0004,s0158,s0237,s0239,s0274,s0299,s0300,s0301,s0302".split(",")
    for field in ("writer_bindings", "reader_bindings", "codec_bindings"):
        assert state[field] == state_sources
        assert saved[field] == (saved_writers if field == "writer_bindings" else saved_readers)
    assert state["probe_binding"]["reader_bindings"] == state_sources
    assert saved["probe_binding"]["reader_bindings"] == saved_readers
    assert state["format_descriptor"] == {"kind": "integer", "read_versions": [3], "write_versions": [3], "source_bindings": ["s0158", "s0159"]}
    assert saved["format_descriptor"] == {"kind": "literal", "read_versions": ["reading-session-v1"],
        "write_versions": ["reading-session-v1"], "source_bindings": ["s0158"]}
    for leaf in (state, saved):
        assert closure <= set(leaf["codec_bindings"])
        assert leaf["admission_status"] == "same_contract_only"
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
        assert "fresh-only" in leaf["probe_binding"]["gap"]
        assert "no old-binary or old-package compatibility claim" in leaf["probe_binding"]["gap"].lower()
    uses = {(owner["owner"], leaf["leaf_id"]) for owner in catalog["owners"] for leaf in owner["leaves"]
            if set(leaf["codec_bindings"]) & expected.keys()}
    assert uses == {("yichen.research_reader", "state"), ("yichen.research_reader", "saved-reading-session")}


@pytest.mark.parametrize("leaf_id", ["state", "saved-reading-session"])
@pytest.mark.parametrize("field", ["writer_bindings", "reader_bindings", "codec_bindings", "probe_binding"])
@pytest.mark.parametrize("source_id", ["s0237", "s0239", "s0299", "s0300", "s0301", "s0302"])
def test_reader_image_baseline_refuses_incomplete_image_codec_closure(leaf_id: str, field: str, source_id: str) -> None:
    catalog = _catalog()
    leaf = _leaf(catalog, "yichen.research_reader", leaf_id)
    binding = leaf["probe_binding"]["reader_bindings"] if field == "probe_binding" else leaf[field]
    binding.remove(source_id)
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="owner/leaf/root/codec footprint"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id", ["s0299", "s0300", "s0301", "s0302"])
def test_reader_image_baseline_refuses_removing_a_new_source_even_with_both_leaf_refs_removed(source_id: str) -> None:
    catalog = _catalog()
    catalog["source_bindings"] = [binding for binding in catalog["source_bindings"] if binding["source_id"] != source_id]
    for leaf_id in ("state", "saved-reading-session"):
        leaf = _leaf(catalog, "yichen.research_reader", leaf_id)
        for field in ("writer_bindings", "reader_bindings", "codec_bindings"):
            leaf[field].remove(source_id)
        leaf["probe_binding"]["reader_bindings"].remove(source_id)
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="audited.*footprint"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, selector", [
    ("s0299", "typescript:declaration:parseDeliveredReadingImages"),
    ("s0300", "typescript:module"),
    ("s0301", "typescript:literal:MAX_COMPONENT_TASK_IMAGE_BYTES"),
    ("s0302", "typescript:literal:MAX_PACKAGE_BYTES"),
])
def test_reader_image_baseline_keeps_the_exact_reviewed_selectors(source_id: str, selector: str) -> None:
    catalog = _catalog()
    next(binding for binding in catalog["source_bindings"] if binding["source_id"] == source_id)["selector"] = selector
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="source selector differs from audited producer footprint"):
        CHECKER.validate_catalog_coverage(catalog)


def test_reader_image_codec_and_png_budgets_detect_actual_source_drift(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    catalog = _catalog()
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    changes = {
        "s0299": ("Object.keys(value).length > 16", "Object.keys(value).length > 17"),
        "s0300": ('inspectOfficeRasterBytes(bytes, "image/png")', 'inspectOfficeRasterBytes(bytes, "image/jpeg")'),
        "s0301": ("2 * 1024 * 1024", "3 * 1024 * 1024"),
        "s0302": ("8 * 1024 * 1024", "9 * 1024 * 1024"),
    }
    changed_bindings = []
    for identifier, (old, new) in changes.items():
        binding = sources[identifier]
        source = (ROOT / binding["path"]).read_text(encoding="utf-8")
        assert source.count(old) == 1
        path = tmp_path / f"{identifier}.ts"
        path.write_text(source.replace(old, new), encoding="utf-8")
        changed_bindings.append(dict(binding, path=path.name))
    changed = CHECKER.catalog_source_snapshots({"source_bindings": changed_bindings}, root=tmp_path)
    for identifier in changes:
        assert changed[identifier] != {key: sources[identifier][key] for key in ("sha256", "value") if key in sources[identifier]}
        snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source} for source in catalog["source_bindings"]}
        snapshots[identifier] = changed[identifier]
        monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _, values=snapshots: values)
        failures = CHECKER.persistent_catalog_failures()
        assert len(failures) == 1 and f"source codec changed: {identifier}" in failures[0]


@pytest.mark.parametrize("mutation", [
    "main_old_reader", "main_old_writer", "owner_old_reader", "target_future", "baseline_missing",
    "history_path", "reference_unversioned", "projection_future", "saved_instance_root", "saved_instance_scope",
    "saved_task_state", "finalization_future", "finalization_cold", "finalization_parent", "publisher_wrapper",
    "native_reader", "member_root", "source_metadata_helpers", "candidate_dependency", "runtime_claim", "atomic_parent_path",
])
def test_reconciled_baseline_refuses_false_compatibility_or_misassigned_ownership(mutation: str) -> None:
    catalog = _catalog()
    state = _leaf(catalog, "yichen.research_reader", "state")
    owner = _leaf(catalog, "yichen.research_reader", "task-owner")
    saved = _leaf(catalog, "yichen.research_reader", "saved-reading-session")
    finalization = _leaf(catalog, "yichen.component_user_data", "caller-handoff-finalization")
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    if mutation == "main_old_reader":
        state["format_descriptor"]["read_versions"] = [1, 2, 3]
    elif mutation == "main_old_writer":
        state["format_descriptor"]["write_versions"] = [2, 3]
    elif mutation == "owner_old_reader":
        owner["format_descriptor"]["read_versions"] = [1, 2, 3]
    elif mutation == "target_future":
        _leaf(catalog, "yichen.research_reader", "task-target")["format_descriptor"]["read_versions"] = [1, 2]
        _leaf(catalog, "yichen.research_reader", "task-target")["format_descriptor"]["write_versions"] = [2]
    elif mutation == "baseline_missing":
        next(entry for entry in catalog["owners"] if entry["owner"] == "yichen.research_reader")["leaves"] = [
            leaf for leaf in next(entry for entry in catalog["owners"] if entry["owner"] == "yichen.research_reader")["leaves"]
            if leaf["leaf_id"] != "task-baseline"]
    elif mutation == "history_path":
        history = _leaf(catalog, "yichen.research_reader", "task-history")
        history["root_binding"]["paths"] = [history["root_binding"]["paths"][0].replace("reading-history-", "reading-task-")]
    elif mutation == "reference_unversioned":
        _leaf(catalog, "yichen.research_reader", "correction-reference")["format_descriptor"] = {"kind": "unversioned_codec"}
    elif mutation == "projection_future":
        projection = _leaf(catalog, "yichen.research_reader", "correction-source-projection")["format_descriptor"]
        projection["read_versions"], projection["write_versions"] = [1, 2], [2]
    elif mutation == "saved_instance_root":
        saved["root_binding"] = dict(state["root_binding"])
    elif mutation == "saved_instance_scope":
        saved["scope_binding"] = "instance"
    elif mutation == "saved_task_state":
        saved["format_descriptor"]["read_versions"].append("research-reader-state")
    elif mutation == "finalization_future":
        finalization["format_descriptor"]["read_versions"], finalization["format_descriptor"]["write_versions"] = [1, 2], [2]
    elif mutation == "finalization_cold":
        finalization["admission_status"] = "cold_recovery"
    elif mutation == "finalization_parent":
        finalization["parent"] = "document-container"
    elif mutation == "publisher_wrapper":
        sources["s0151"]["selector"] = "rust:items:fn.atomic_replace_in_root,fn.ensure_component_root,fn.existing_component_root,fn.read_from_root"
    elif mutation == "native_reader":
        _leaf(catalog, "yichen.component_user_data", "document-container")["reader_bindings"].remove("s0279")
    elif mutation == "member_root":
        sources["s0152"]["selector"] = "rust:items:enum.MemberStorageLayout,struct.MemberComponentDataScope"
    elif mutation == "source_metadata_helpers":
        sources["s0163"]["selector"] = "typescript:items:PreparedReadingSource,validatePreparedSource"
    elif mutation == "candidate_dependency":
        _leaf(catalog, "yichen.research_reader", "correction-reference")["dependencies"].remove("leaf:yichen.research_reader/task-baseline")
    elif mutation == "runtime_claim":
        finalization["probe_binding"]["runtime_status"] = "runtime_verified"
    elif mutation == "atomic_parent_path":
        _leaf(catalog, "yichen.component_user_data", "atomic-replacement")["root_binding"]["paths"].remove(
            "component-user-data/{component}/{file}/__yichen_write_{id}.tmp")
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, old, new", [
    ("s0005", '"identifier": "io.yichen.desktop"', '"identifier": "io.other.desktop"'),
    ("s0151", "publish_component_user_data_file(source, target, true)", "publish_component_user_data_file(source, target, false)"),
    ("s0152", "yichen.member-component-storage.v2", "yichen.member-component-storage.v3"),
    ("s0163", "const presetQuoteCodePoints = 64;", "const presetQuoteCodePoints = 96;"),
    ("s0265", "MAX_UNSETTLED_READER_TASKS = 8", "MAX_UNSETTLED_READER_TASKS = 9"),
    ("s0267", "|| await this.documents.digest(snapshot.bytes) !== reference.sha256", "|| false && await this.documents.digest(snapshot.bytes) !== reference.sha256"),
    ("s0272", "entry.targetBindingSha256 !== reference.targetBindingSha256", "false && entry.targetBindingSha256 !== reference.targetBindingSha256"),
    ("s0273", '"baselineNamespace,baselineSha256,format,version"', '"baselineNamespace,format,version"'),
    ("s0275", 'self.runtime_release != "unattested"', 'self.runtime_release != "released"'),
    ("s0277", "mode != PrivateToolOwnerFinalizationMode::FirstPublish", "mode == PrivateToolOwnerFinalizationMode::FirstPublish"),
    ("s0278", "let flags = MOVEFILE_WRITE_THROUGH", "let flags = 0"),
    ("s0279", "const DOCUMENT_VERSION: u16 = 1;", "const DOCUMENT_VERSION: u16 = 2;"),
    ("s0280", "serde_json::Value::Array(values.into_iter().map(sorted).collect())", "serde_json::Value::Array(values)"),
    ("s0294", '"pending-credentials.v1.json"', '"pending-credentials.v2.json"'),
    ("s0294", 'serde(rename_all = "snake_case")', 'serde(rename_all = "camelCase")'),
    ("s0294", "pending.scope != self.scope", "pending.scope == self.scope"),
    ("s0294", "!retired_reference(records, entry)", "retired_reference(records, entry)"),
    ("s0294", "schema_version: u16,", "schema_version: u32,"),
    ("s0295", "PENDING_CREDENTIAL_SCHEMA_VERSION: u16 = 1;", "PENDING_CREDENTIAL_SCHEMA_VERSION: u16 = 2;"),
    ("s0296", '"runtime_state/beichen_hub/governance/credential-retirements"',
        '"runtime_state/beichen_hub/governance/other-retirements"'),
    ("s0297", "credential_retirement_snapshot(&database_name)", 'credential_retirement_snapshot("foreign_workspace")'),
    ("s0298", ".isolation_level(IsolationLevel::ReadCommitted)", ".isolation_level(IsolationLevel::RepeatableRead)"),
    ("s0298", "if database_name != expected_database_name {", "if database_name == expected_database_name {"),
    ("s0298", "SET LOCAL lock_timeout='500ms'; SET LOCAL statement_timeout='2s'",
        "SET LOCAL lock_timeout='0'; SET LOCAL statement_timeout='0'"),
    ("s0298", "lock_governance_state(transaction).map(|(revision, _)| revision)", "Ok(1)"),
    pytest.param("s0026", "staged.preserve_for_retirement();", "drop(staged);", id="credential_lifecycle_server_public_reference_retention"),
    pytest.param("s0039", "secrets.store_new(secret_ref, private_key).is_err()", "secrets.store_new(secret_ref, private_key).is_ok()",
        id="credential_lifecycle_tls_create_ownership"),
    pytest.param("s0039", ".create_new(true)", ".create_new(false)", id="credential_lifecycle_tls_stage_no_replace"),
    pytest.param("s0039", "publish_new_metadata(&temporary, target)", "publish_new_metadata(&temporary, &temporary)",
        id="credential_lifecycle_tls_publication_target"),
    pytest.param("s0039", "yichen_webview_native::durable_move(temporary, target, false)",
        "yichen_webview_native::durable_move(temporary, target, true)", id="credential_lifecycle_tls_publish_no_replace"),
    pytest.param("s0039", "wire.device_id != device_id", "wire.device_id == device_id", id="credential_lifecycle_tls_reopen_device_scope"),
    pytest.param("s0294", ".custom_flags(0x00200000)", ".custom_flags(0x04000000)", id="credential_lifecycle_governance_persistent_empty_lock"),
])
def test_reconciled_baseline_detects_actual_codec_root_or_publisher_drift(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == source_id)
    source = (ROOT / binding["path"]).read_text(encoding="utf-8")
    assert source.count(old) == 1
    path = tmp_path / (binding["path"] if source_id == "s0005" else Path(binding["path"]).name)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(source.replace(old, new), encoding="utf-8")
    if binding["selector"].startswith("typescript:"):
        changed = CHECKER.catalog_source_snapshots({"source_bindings": [dict(binding, path=path.name)]}, root=tmp_path)[source_id]
    else:
        changed = CHECKER.source_snapshot(path, binding["selector"])
    expected = {key: binding[key] for key in ("sha256", "value") if key in binding}
    assert changed != expected
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in catalog["source_bindings"]}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


def test_tauri_persistence_projection_excludes_only_release_version_and_proves_the_exact_a07_preimage(tmp_path: Path) -> None:
    binding = next(source for source in _catalog()["source_bindings"] if source["source_id"] == "s0005")
    previous = json.loads((ROOT / "apps/yichen-maintenance/tests/fixtures/a07/yichen-release-manifest.json").read_text(encoding="utf-8"))
    old_binding = next(source for source in previous["maintenance"]["persistent_owner_catalog"]["source_bindings"]
                       if source["source_id"] == "s0005")
    document = json.loads((ROOT / binding["path"]).read_text(encoding="utf-8"))
    path = tmp_path / binding["path"]
    path.parent.mkdir(parents=True)
    document["version"] = "0.1.0"
    path.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
    assert CHECKER.source_snapshot(path, "json:document") == {"sha256": old_binding["sha256"]}
    assert binding["selector"] == "json:tauri-config-without-release-version"
    assert binding["sha256"] == "d94da70cc101c0ace5fae10f0ea388da43573b5190e35ba8f9ab7744e06c35ab"
    for version in ("0.1.0", "0.1.1", "0.1.2"):
        document["version"] = version
        path.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
        assert CHECKER.source_snapshot(path, binding["selector"]) == {"sha256": binding["sha256"]}


@pytest.mark.parametrize("mutation", ["identifier", "origin", "https-origin", "profile", "bundle", "nested-version", "other-field"])
def test_tauri_persistence_projection_keeps_every_nonrelease_field_bound(tmp_path: Path, mutation: str) -> None:
    binding = next(source for source in _catalog()["source_bindings"] if source["source_id"] == "s0005")
    document = json.loads((ROOT / binding["path"]).read_text(encoding="utf-8"))
    if mutation == "identifier": document["identifier"] = "io.other.desktop"
    elif mutation == "origin": document["build"]["devUrl"] = "http://127.0.0.1:1421"
    elif mutation == "https-origin": document["app"]["windows"][0]["useHttpsScheme"] = True
    elif mutation == "profile": document["app"]["windows"][0]["dataDirectory"] = "other-profile"
    elif mutation == "bundle": document["bundle"]["active"] = True
    elif mutation == "nested-version": document["bundle"]["version"] = "changed-nested-version"
    else: document["productName"] += " changed"
    path = tmp_path / binding["path"]
    path.parent.mkdir(parents=True)
    path.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
    assert CHECKER.source_snapshot(path, binding["selector"]) != {"sha256": binding["sha256"]}


def test_tauri_release_projection_is_not_a_generic_json_exclusion(tmp_path: Path) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0005")
    binding["path"] = "apps/yichen-remote-client/src-tauri/tauri.conf.json"
    with pytest.raises(ValueError, match="limited to its audited construction source"):
        CHECKER.validate_persistent_catalog(catalog)
    path = tmp_path / "other.json"
    path.write_text('{"version":"0.1.1","identifier":"io.yichen.desktop"}', encoding="utf-8")
    with pytest.raises(ValueError, match="audited path"):
        CHECKER.source_snapshot(path, binding["selector"])
    path = tmp_path / CHECKER.TAURI_PERSISTENCE_PATH
    path.parent.mkdir(parents=True)
    path.write_text('{"identifier":"io.yichen.desktop"}', encoding="utf-8")
    with pytest.raises(ValueError, match="explicit release version"):
        CHECKER.source_snapshot(path, binding["selector"])


@pytest.mark.parametrize("version", [2, 4, True])
def test_reconciled_baseline_refuses_a_stale_or_invented_reader_family(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, version: int,
) -> None:
    matrix = json.loads(CHECKER.SIDECAR_MATRIX_PATH.read_text(encoding="utf-8"))
    next(family for family in matrix["families"] if family["owner"] == "yichen.research_reader")["target_version"] = version
    path = tmp_path / "sidecar.json"
    path.write_text(json.dumps(matrix), encoding="utf-8")
    monkeypatch.setattr(CHECKER, "SIDECAR_MATRIX_PATH", path)
    monkeypatch.setattr(CHECKER, "current_persistent_schema_versions", lambda: PERSISTENT_VERSIONS)
    assert CHECKER.sidecar_schema_failures()


def test_reconciled_baseline_does_not_weaken_the_original_upgrade_admission() -> None:
    source = (ROOT / "apps/yichen-maintenance/src/manifest.rs").read_text(encoding="utf-8")
    transition = source.split("pub fn validate_program_only_transition(", 1)[1].split("pub(crate) fn verify_replaceable_program", 1)[0]
    exact_source = transition.index("if !candidate.validated_from_build_ids.contains(build)")
    reviewed = transition.index("p17_bootstrap::classify_current_target")
    same_owner = transition.index("if old.persistent_owner_catalog == new.persistent_owner_catalog")
    assert exact_source < reviewed < same_owner
    assert 'return Err("maintenance.compatible_combination_not_approved".into());' in transition[exact_source:reviewed]
    assert "old.sidecar_schema_matrix != new.sidecar_schema_matrix" in transition
    assert transition.strip().endswith('Err("maintenance.owner_migration_requires_supported_validator".into())\n    }')


@pytest.mark.parametrize("mutation", ["legacy_path", "host_root", "host_version", "projection_version"])
def test_support_log_catalog_cannot_expand_the_reviewed_persistence_contract(mutation: str) -> None:
    catalog = _catalog()
    events = _leaf(catalog, "beichen.evidence", "system-events")
    host = _leaf(catalog, "yichen.diagnostics", "support-log")
    if mutation == "legacy_path":
        events["root_binding"]["paths"].pop()
    elif mutation == "host_root":
        host["root_binding"]["root_id"] = "OWNER_INJECTED"
    elif mutation == "host_version":
        host["format_descriptor"]["read_versions"] = [1, 2]
    else:
        events["format_descriptor"]["fields"][1]["descriptor"]["read_versions"] = [2, 3]
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_catalog_coverage(catalog)


def test_governance_pending_public_references_have_an_independent_scoped_v1_catalog_contract() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    owner = next(owner for owner in catalog["owners"] if owner["owner"] == "beichen.governance")
    assert [leaf["leaf_id"] for leaf in owner["leaves"]] == [
        "pending-credential-retirements", "protected-credential-and-signer"]
    pending, protected = owner["leaves"]
    assert pending["root_binding"] == {
        "root_id": "BEICHEN",
        "paths": ["runtime_state/beichen_hub/governance/credential-retirements/{id}/pending-credentials.v1.json"],
        "construction_sources": ["s0001", "s0296"],
    }
    assert pending["scope_binding"] == "identity_sidecar" and pending["parent"] is None
    assert pending["format_descriptor"] == {
        "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0295"]}
    assert pending["writer_bindings"] == ["s0294", "s0297"]
    assert pending["reader_bindings"] == pending["codec_bindings"] == ["s0294", "s0297", "s0298"]
    assert pending["dependencies"] == [
        "leaf:beichen.governance/protected-credential-and-signer", "leaf:yichen.identity/device"]
    assert pending["preservation"] == "pending_responsibility" and pending["admission_status"] == "same_contract_only"
    assert pending["probe_binding"]["runtime_status"] == "not_runtime_verified"
    assert pending["probe_binding"]["reader_bindings"] == pending["reader_bindings"]
    assert "public-reference metadata only" in pending["probe_binding"]["gap"]
    assert "empty writer lock persists and carries no retirement authority" in pending["probe_binding"]["gap"]
    assert protected["root_binding"] == {
        "root_id": "OS_PROTECTED",
        "paths": ["beichen.governance.receiptsigner.v1", "beichengovernance.{credential_id}.{credential_revision}"],
        "construction_sources": ["s0025"],
    }
    assert protected["format_descriptor"] == {
        "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0025"]}
    assert protected["codec_bindings"] == ["s0025"] and protected["preservation"] == "authoritative"
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    assert sources["s0294"]["path"] == sources["s0295"]["path"] == "apps/yichen-desktop/src-tauri/src/governance_credential_retirement.rs"
    assert sources["s0294"]["selector"] == "rust:module"
    assert sources["s0295"]["selector"] == "rust:const:PENDING_CREDENTIAL_SCHEMA_VERSION" and sources["s0295"]["value"] == 1
    assert sources["s0296"]["selector"] == "rust:fn:authenticated_governance_retirement_scope"
    assert sources["s0297"]["selector"] == "rust:fn:load_host"
    assert sources["s0298"]["path"] == "crates/yichen-xingshi-runtime/src/governance.rs"
    assert set(sources["s0298"]["selector"].removeprefix("rust:items:").split(",")) == {
        "enum.GovernanceCredentialState", "fn.credential_retirement_snapshot", "fn.lock_governance_revision",
        "fn.lock_governance_state", "fn.positive_u64", "fn.row_to_external_core",
        "fn.row_to_external_core_without_governance", "fn.try_client", "struct.ExternalCoreAdminRecord",
    }
    previous = json.loads(json.dumps(catalog))
    next(owner for owner in previous["owners"] if owner["owner"] == "beichen.governance")["leaves"].pop(0)
    with pytest.raises(ValueError, match="incomplete owner or leaf coverage"):
        CHECKER.validate_persistent_catalog(catalog, reference=previous)


@pytest.mark.parametrize("mutation", [
    "missing_leaf", "root", "scope", "device_path", "filename", "lease_authority", "temporary_authority",
    "parent", "protected_dependency", "device_dependency", "root_constructor", "host_reader", "settled_snapshot",
    "future_schema", "invented_legacy", "unversioned", "boolean_schema", "authoritative", "runtime_claim",
    "writer_missing", "narrowed_codec", "snapshot_lock_source",
])
def test_governance_pending_catalog_rejects_missing_misbound_or_invented_contracts(mutation: str) -> None:
    catalog = _catalog()
    pending = _leaf(catalog, "beichen.governance", "pending-credential-retirements")
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    if mutation == "missing_leaf":
        next(owner for owner in catalog["owners"] if owner["owner"] == "beichen.governance")["leaves"].remove(pending)
    elif mutation == "root":
        pending["root_binding"]["root_id"] = "OS_PROTECTED"
    elif mutation == "scope":
        pending["scope_binding"] = "workspace"
    elif mutation in {"device_path", "filename"}:
        old, new = ("{id}", "{person}") if mutation == "device_path" else ("pending-credentials.v1.json", "pending-credentials.json")
        pending["root_binding"]["paths"] = [path.replace(old, new) for path in pending["root_binding"]["paths"]]
    elif mutation in {"lease_authority", "temporary_authority"}:
        filename = "retirement-writer.lock" if mutation == "lease_authority" else ".pending-{id}.tmp"
        pending["root_binding"]["paths"] = sorted(pending["root_binding"]["paths"] + [
            f"runtime_state/beichen_hub/governance/credential-retirements/{{id}}/{filename}"])
    elif mutation == "parent":
        pending["parent"] = "protected-credential-and-signer"
    elif mutation in {"protected_dependency", "device_dependency"}:
        dependency = "beichen.governance/protected-credential-and-signer" if mutation == "protected_dependency" else "yichen.identity/device"
        pending["dependencies"].remove("leaf:" + dependency)
    elif mutation == "root_constructor":
        pending["root_binding"]["construction_sources"].remove("s0296")
    elif mutation == "host_reader":
        pending["reader_bindings"].remove("s0297")
    elif mutation == "settled_snapshot":
        pending["reader_bindings"].remove("s0298")
    elif mutation == "future_schema":
        pending["format_descriptor"]["read_versions"], pending["format_descriptor"]["write_versions"] = [1, 2], [2]
    elif mutation == "invented_legacy":
        pending["format_descriptor"]["read_versions"] = [1, 2]
    elif mutation == "unversioned":
        pending["format_descriptor"] = {"kind": "unversioned_codec"}
    elif mutation == "boolean_schema":
        pending["format_descriptor"]["read_versions"] = pending["format_descriptor"]["write_versions"] = [True]
    elif mutation == "authoritative":
        pending["preservation"] = "authoritative"
    elif mutation == "runtime_claim":
        pending["probe_binding"]["runtime_status"] = "runtime_verified"
    elif mutation == "writer_missing":
        pending["writer_bindings"].remove("s0294")
    elif mutation == "narrowed_codec":
        sources["s0294"]["selector"] = "rust:struct:PendingCredentials"
    elif mutation == "snapshot_lock_source":
        sources["s0298"]["selector"] = sources["s0298"]["selector"].replace(",fn.lock_governance_state", "")
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


def test_credential_lifecycle_catalog_preserves_existing_tls_and_runtime_wire_versions() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    assert sources["s0039"]["selector"] == (
        "rust:items:fn.metadata_path,fn.publish_new_metadata,fn.stage_new_metadata,fn.store_new_material,"
        "impl.PersonalTlsMaterialStore,struct.PersonalTlsMetadata")
    assert sources["s0026"]["selector"] == (
        "rust:items:fn.create,fn.descriptor_from_wire,fn.from_bytes,fn.material_aad,fn.read_descriptor,fn.to_bytes,"
        "fn.validate_revocation_marker,struct.ServerRuntimeCredentialWire,struct.ServerRuntimeSealedMaterialWire")
    assert sources["s0040"]["value"] == sources["s0027"]["value"] == sources["s0029"]["value"] == 1
    tls = _leaf(catalog, "yichen.interconnect", "personal-tls")
    assert tls["root_binding"] == {
        "root_id": "IDENTITY", "paths": ["interconnect/personal-tls.json"], "construction_sources": ["s0039"]}
    assert tls["scope_binding"] == "person" and tls["dependencies"] == ["root:OS_PROTECTED"]
    for leaf, format_sources in (
        (tls, ["s0039", "s0040"]),
        (_leaf(catalog, "yichen.server", "runtime-descriptor"), ["s0026", "s0027"]),
        (_leaf(catalog, "yichen.server", "sealed-materials"), ["s0026", "s0029"]),
    ):
        assert leaf["format_descriptor"] == {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": format_sources}
        assert leaf["admission_status"] == "same_contract_only"
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"


@pytest.mark.parametrize("missing", [
    "fn.metadata_path", "fn.publish_new_metadata", "fn.stage_new_metadata", "fn.store_new_material",
    "impl.PersonalTlsMaterialStore", "struct.PersonalTlsMetadata",
])
def test_credential_lifecycle_catalog_rejects_incomplete_tls_publication_sources(missing: str) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0039")
    items = binding["selector"].removeprefix("rust:items:").split(",")
    items.remove(missing)
    binding["selector"] = "rust:items:" + ",".join(items)
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="audited producer footprint"):
        CHECKER.validate_catalog_coverage(catalog)



def test_annotation_catalog_registers_independent_objects_without_reviving_instance_deletion() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    owner = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.annotations")
    assert [leaf["leaf_id"] for leaf in owner["leaves"]] == ["body", "local-object"]
    body, local = owner["leaves"]
    assert body["root_binding"]["paths"] == ["annotations/{component}/{id}.v1.json"]
    assert local["root_binding"] == {
        "root_id": "IDENTITY", "paths": ["annotations/{component}/objects/{hash}.v1.json"],
        "construction_sources": ["s0128", "s0243", "s0245"],
    }
    assert local["scope_binding"] == "person" and local["parent"] is None
    assert local["writer_bindings"] == ["s0243", "s0244"]
    assert local["reader_bindings"] == local["codec_bindings"] == ["s0128", "s0243", "s0244", "s0245"]
    for leaf in owner["leaves"]:
        assert leaf["format_descriptor"] == {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0246"]}
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
        assert leaf["admission_status"] == "same_contract_only"
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    assert "Deletion" not in sources["s0128"]["selector"]
    assert "deletion_journal" not in sources["s0128"]["selector"]
    for identifier in ("s0128", "s0243", "s0244", "s0245", "s0246"):
        binding = sources[identifier]
        assert CHECKER.source_snapshot(ROOT / binding["path"], binding["selector"]) == {
            key: binding[key] for key in ("sha256", "value") if key in binding}


def test_search_documents_catalog_keeps_personal_roots_credentials_and_real_formats() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    search = _leaf(catalog, "beichen.settings", "search-channels")
    web = _leaf(catalog, "yichen.llm_workbench", "web-management")
    documents = _leaf(catalog, "beichen.documents", "ordinary-text")
    assert search["root_binding"] == {
        "root_id": "BEICHEN", "paths": ["runtime_state/beichen_hub/search_channels.json"],
        "construction_sources": ["s0247", "s0248", "s0372", "s0401", "s0424", "s0425"],
    }
    assert web["root_binding"] == {
        "root_id": "WORKBENCH", "paths": ["config/search.json", "v2_control/search.json", "v2_control/web_management.json"],
        "construction_sources": ["s0356"],
    }
    assert search["format_descriptor"] == {
        "kind": "literal", "read_versions": ["1.0", "2.0"], "write_versions": ["1.0", "2.0"],
        "source_bindings": ["s0249", "s0558"],
    }
    assert search["preservation"] == "authoritative"
    assert search["dependencies"] == []
    assert search["writer_bindings"] == ["s0248", "s0424", "s0425"]
    assert search["reader_bindings"] == ["s0248", "s0403", "s0424", "s0425"]
    credentials = _leaf(catalog, "yichen.llm_workbench", "credentials-bootstrap")
    channels = _leaf(catalog, "yichen.llm_workbench", "provider-channels")
    assert credentials["root_binding"]["paths"] == ["v2_control/legacy_catalog_bootstrap.json", "v2_control/secrets.json"]
    assert channels["root_binding"]["paths"] == ["config/channels.json", "v2_control/channels.json"]
    assert _leaf(catalog, "yichen.llm_workbench", "control-settings")["root_binding"]["paths"] == ["v2_control/settings.json"]
    assert _leaf(catalog, "yichen.llm_workbench", "management-catalog")["root_binding"]["paths"] == [
        "v2_control/managed_assets/skills/sha256/{hash}.md", "v2_control/managed_catalog.json"]
    assert _leaf(catalog, "beichen.settings", "model-channels")["dependencies"] == ["root:OS_PROTECTED"]
    for leaf in (web, credentials, channels):
        assert leaf["writer_bindings"] == leaf["dependencies"] == []
        assert leaf["reader_bindings"] == leaf["codec_bindings"] == ["s0356"]
        assert leaf["format_descriptor"] == {"kind": "opaque_bytes"} and leaf["preservation"] == "historical_readonly"
    assert documents["root_binding"] == {
        "root_id": "BEICHEN", "paths": ["documents/{file}"],
        "construction_sources": ["s0247", "s0250", "s0252", "s0253"],
    }
    assert documents["format_descriptor"] == {
        "kind": "external_format",
        "name": "UTF-8 ordinary text; optional BOM and preserved newlines; no versioned container",
    }
    assert documents["writer_bindings"] == documents["reader_bindings"] == ["s0250", "s0251"]
    assert documents["preservation"] == "opaque_authority"
    for leaf in (search, web, documents):
        assert leaf["scope_binding"] == "identity_sidecar" and leaf["parent"] is None
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
        assert leaf["admission_status"] == "same_contract_only"
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    assert {"s0109", "s0110", "s0254", "s0255", "s0256", "s0257", "s0376"}.isdisjoint(sources)
    source_ids = {f"s{number:04d}" for number in range(247, 254)} | {
        "s0108", "s0356", "s0372", "s0401", "s0403", "s0404", "s0424", "s0425", "s0558",
    }
    for identifier in sorted(source_ids):
        binding = sources[identifier]
        assert CHECKER.source_snapshot(ROOT / binding["path"], binding["selector"]) == {
            key: binding[key] for key in ("sha256", "value") if key in binding}


@pytest.mark.parametrize("mutation", [
    "missing-search", "missing-web", "missing-documents", "beichen-workbench-root", "web-beichen-root",
    "document-instance-scope", "document-instance-path", "document-container-version", "document-format-claim",
    "foreign-credential-owner", "shared-beichen-credentials", "missing-shared-writer", "missing-root-construction",
    "search-future-version", "web-future-version", "fake-runtime-verification", "rewritten-old-credential-owner",
])
def test_search_documents_catalog_refuses_missing_or_misassigned_owner_contracts(mutation: str) -> None:
    catalog = _catalog()
    search = _leaf(catalog, "beichen.settings", "search-channels")
    web = _leaf(catalog, "yichen.llm_workbench", "web-management")
    documents = _leaf(catalog, "beichen.documents", "ordinary-text")
    if mutation.startswith("missing-") and mutation in {"missing-search", "missing-web", "missing-documents"}:
        target = {"missing-search": search, "missing-web": web, "missing-documents": documents}[mutation]
        if target is documents:
            catalog["owners"] = [owner for owner in catalog["owners"] if owner["owner"] != "beichen.documents"]
        else:
            for owner in catalog["owners"]:
                owner["leaves"] = [leaf for leaf in owner["leaves"] if leaf is not target]
    elif mutation == "beichen-workbench-root":
        search["root_binding"]["root_id"] = "WORKBENCH"
    elif mutation == "web-beichen-root":
        web["root_binding"]["root_id"] = "BEICHEN"
    elif mutation == "document-instance-scope":
        documents["scope_binding"] = "instance"
    elif mutation == "document-instance-path":
        documents["root_binding"]["paths"] = ["documents/instances/{id}/{file}"]
    elif mutation == "document-container-version":
        documents["format_descriptor"] = {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0250"],
        }
    elif mutation == "document-format-claim":
        documents["format_descriptor"]["name"] = "Instance-owned V1 text container with cross-process CAS"
    elif mutation == "foreign-credential-owner":
        web["dependencies"] = ["leaf:beichen.settings/search-channels"]
    elif mutation == "shared-beichen-credentials":
        search["dependencies"] = ["leaf:yichen.llm_workbench/credentials-bootstrap"]
    elif mutation == "missing-shared-writer":
        documents["writer_bindings"] = ["s0250"]
    elif mutation == "missing-root-construction":
        search["root_binding"]["construction_sources"] = ["s0248"]
    elif mutation in {"search-future-version", "web-future-version"}:
        descriptor = (search if mutation == "search-future-version" else web)["format_descriptor"]
        descriptor["read_versions"], descriptor["write_versions"] = ["1.0", "2.0", "3.0"], ["3.0"]
    elif mutation == "fake-runtime-verification":
        search["probe_binding"]["runtime_status"] = "runtime_verified"
    else:
        _leaf(catalog, "yichen.llm_workbench", "credentials-bootstrap")["reader_bindings"] = ["s0109", "s0257"]
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, old, new", [
    ("s0247", 'self.project_root / "runtime_state" / "beichen_hub" / "search_channels.json"',
     'self.project_root / "runtime_state" / "beichen_hub" / "foreign_search_channels.json"'),
    ("s0248", 'content["api_key"] = value.api_key.get_secret_value()',
     'content["foreign_api_key"] = value.api_key.get_secret_value()'),
    ("s0249", 'schema_version: Literal["1.0"] = "1.0"', 'schema_version: Literal["2.0"] = "2.0"'),
    ("s0250", 'files.resolver.workspace_root / "documents"', 'files.resolver.workspace_root / "instances"'),
    ("s0251", 'with _file_write_lock(target.path):', 'with _file_write_lock(target.root):'),
    ("s0252", 'if any(part == ".." for part in parts):', 'if False and any(part == ".." for part in parts):'),
    ("s0253", 'workspace_root=workspace_root,', 'workspace_root=project_root,'),
    ("s0403", 'return self._owner.read_configuration().primary_channel("workbench")',
     'return self._owner.read_configuration().primary_channel("beichen")'),
    ("s0558", 'schema_version: Literal["2.0"] = "2.0"', 'schema_version: Literal["3.0"] = "3.0"'),
])
def test_search_documents_catalog_detects_actual_owner_root_codec_credential_and_revision_drift(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == source_id)
    source = (ROOT / binding["path"]).read_text(encoding="utf-8")
    assert source.count(old) == 1
    path = tmp_path / "search-document-owner.py"
    path.write_text(source.replace(old, new), encoding="utf-8")
    changed = CHECKER.source_snapshot(path, binding["selector"])
    assert changed != {key: binding[key] for key in ("sha256", "value") if key in binding}
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in catalog["source_bindings"]}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


@pytest.mark.parametrize("mutation", ["instance-path", "instance-scope", "version", "writer", "retired-selector", "retired-leaf"])
def test_annotation_catalog_rejects_invented_instance_ownership_and_retired_contracts(mutation: str) -> None:
    catalog = _catalog()
    local = _leaf(catalog, "yichen.annotations", "local-object")
    if mutation == "instance-path":
        local["root_binding"]["paths"] = ["annotations/{component}/{id}.v1.json"]
    elif mutation == "instance-scope":
        local["scope_binding"] = "instance"
    elif mutation == "version":
        local["format_descriptor"]["read_versions"] = [1, 2]
        local["format_descriptor"]["write_versions"] = [2]
    elif mutation == "writer":
        local["writer_bindings"] = ["s0128"]
    elif mutation == "retired-selector":
        next(source for source in catalog["source_bindings"] if source["source_id"] == "s0128")["selector"] = "rust:struct:AnnotationDeletionJournal"
    else:
        local["leaf_id"] = "deletion-journal"
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, old, new", [
    ("s0128", '.join("annotations")', '.join("annotations-v2")'),
    ("s0243", '"objects".to_owned()', '"instances".to_owned()'),
    ("s0243", "scope: LocalAnnotationScope,", "scope: String,"),
    ("s0244", 'target.with_extension("json.backup")', 'target.with_extension("json.previous")'),
    ("s0245", "ReaderDocumentSha256 { sha256: String },", "ReaderDocumentSha256 { digest: String },"),
    ("s0246", "const STORE_VERSION: u16 = 1;", "const STORE_VERSION: u16 = 2;"),
])
def test_annotation_catalog_detects_actual_path_codec_and_recovery_drift(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == source_id)
    source = (ROOT / binding["path"]).read_text(encoding="utf-8")
    assert source.count(old) == 1
    path = tmp_path / "annotation-codec.rs"
    path.write_text(source.replace(old, new), encoding="utf-8")
    changed = CHECKER.source_snapshot(path, binding["selector"])
    assert changed != {key: binding[key] for key in ("sha256", "value") if key in binding}
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in catalog["source_bindings"]}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


@pytest.mark.parametrize(("reads", "writes"), [
    ([2], [2]), ([1, 2], [2]), ([1, 2, 3], [2]), ([1, 2, 3], [3]),
    ([1, 2, 3], [1, 2, 3]), ([1, 2, 3, 4], [2, 3]),
])
def test_catalog_submitted_media_versions_cannot_hide_conversion_or_claim_future_readers(reads: list[int], writes: list[int]) -> None:
    catalog = _catalog()
    descriptor = _leaf(catalog, "yichen.transfer", "submitted-media")["format_descriptor"]
    descriptor["read_versions"], descriptor["write_versions"] = reads, writes
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


def test_submitted_family_targets_its_own_writer_not_the_unchanged_borrowed_v1_constant() -> None:
    family = ("yichen.transfer.conversation_submitted_media", "json", "submitted_media")
    assert CHECKER.current_rust_schema_version(CHECKER.CONVERSATION_CACHE_SCHEMA_PATH,
        "CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION", "u16") == 1
    assert CHECKER.current_rust_schema_version(CHECKER.CONVERSATION_SUBMITTED_SCHEMA_PATH,
        "CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V2", "u16") == 2
    assert CHECKER.current_rust_schema_version(CHECKER.CONVERSATION_SUBMITTED_SCHEMA_PATH,
        "CONVERSATION_SUBMITTED_MEDIA_SCHEMA_VERSION_V3", "u16") == PERSISTENT_VERSIONS[family] == 3


def test_generated_chart_and_internal_cache_catalog_bind_exact_owners_and_current_sources() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    submitted = _leaf(catalog, "yichen.transfer", "submitted-media")
    assert submitted["format_descriptor"]["read_versions"] == [1, 2, 3]
    assert submitted["format_descriptor"]["write_versions"] == [2, 3]
    assert "s0259" in submitted["codec_bindings"]
    assert "s0259" in _leaf(catalog, "yichen.transfer", "receive-cache")["codec_bindings"]
    receiver = _leaf(catalog, "yichen.transfer", "receiver-blob-cache")
    assert receiver["root_binding"]["root_id"] == "WORKSPACE"
    assert receiver["root_binding"]["construction_sources"] == ["s0260", "s0261", "s0264"]
    assert receiver["format_descriptor"]["kind"] == "tuple"
    assert [field["name"] for field in receiver["format_descriptor"]["fields"]] == ["candidate", "manifest", "marker", "payload"]
    manifest = _leaf(catalog, "beichen.data_chart", "source-manifest")
    assert manifest["root_binding"] == {
        "root_id": "BEICHEN", "paths": ["artifacts/data-chart/{hash}/.chart-sources.v1.json"],
        "construction_sources": ["s0262", "s0263"],
    }
    assert manifest["format_descriptor"] == {
        "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0262"],
    }
    assert manifest["dependencies"] == ["leaf:yichen.transfer/submitted-media"]
    source_files = _leaf(catalog, "beichen.data_chart", "source-files")
    assert source_files["parent"] == "source-manifest"
    assert source_files["format_descriptor"] == {"kind": "opaque_bytes"}
    assert source_files["root_binding"]["paths"] == [
        "artifacts/data-chart/{hash}/disclosure.jsonl",
        "artifacts/data-chart/{hash}/outputs/{session}/{file}",
        "artifacts/data-chart/{hash}/sessions/{session}.json",
        "artifacts/data-chart/{hash}/sources/{hash}.json",
    ]
    assert source_files["preservation"] == "pending_responsibility"
    assert source_files["writer_bindings"] == source_files["reader_bindings"] == source_files["codec_bindings"] == ["s0262", "s0263"]
    external = _leaf(catalog, "beichen.data_chart", "external-source-lifecycle")
    assert external["parent"] == "source-manifest"
    assert external["scope_binding"] == "identity_sidecar"
    assert external["root_binding"] == {
        "root_id": "BEICHEN",
        "paths": ["artifacts/data-chart/{hash}/.external-source-lifecycle.v1.json"],
        "construction_sources": ["s0262", "s0263", "s0432"],
    }
    assert external["format_descriptor"] == {
        "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0433"],
    }
    assert external["dependencies"] == ["leaf:beichen.data_chart/source-manifest"]
    assert external["writer_bindings"] == ["s0262", "s0263", "s0432"]
    assert external["preservation"] == "pending_responsibility"
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    for source_id in ["s0213", "s0214", *[f"s{number:04d}" for number in range(258, 265)], "s0432", "s0433"]:
        binding = sources[source_id]
        assert CHECKER.source_snapshot(ROOT / binding["path"], binding["selector"]) == {
            key: binding[key] for key in ("sha256", "value") if key in binding}


@pytest.mark.parametrize("mutation", [
    "legacy-v2-only", "raw-artifacts", "missing-original-document", "document-version", "document-preservation",
    "wrong-receiver-root", "missing-owner-policy", "manifest-version", "thin-chart-dispatch",
    "external-source-root", "external-source-write-version",
])
def test_generated_chart_and_internal_cache_catalog_refuse_unregistered_or_relabelled_ownership(mutation: str) -> None:
    catalog = _catalog()
    if mutation == "legacy-v2-only":
        _leaf(catalog, "yichen.transfer", "submitted-media")["format_descriptor"]["read_versions"] = [1, 2]
    elif mutation == "raw-artifacts":
        _leaf(catalog, "beichen.data_chart", "source-files")["root_binding"]["paths"] = ["artifacts/{file}"]
    elif mutation == "missing-original-document":
        _leaf(catalog, "beichen.data_chart", "source-files")["root_binding"]["paths"].remove(
            "artifacts/data-chart/{hash}/sources/{hash}.json")
    elif mutation == "document-version":
        _leaf(catalog, "beichen.data_chart", "source-files")["format_descriptor"] = {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0262"],
        }
    elif mutation == "document-preservation":
        _leaf(catalog, "beichen.data_chart", "source-files")["preservation"] = "derived_with_authority"
    elif mutation == "wrong-receiver-root":
        _leaf(catalog, "yichen.transfer", "receiver-blob-cache")["root_binding"]["root_id"] = "BEICHEN"
    elif mutation == "missing-owner-policy":
        _leaf(catalog, "yichen.transfer", "receive-cache")["codec_bindings"].remove("s0259")
    elif mutation == "thin-chart-dispatch":
        binding = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0263")
        assert "method.DataChartService._execute_scoped," in binding["selector"]
        binding["selector"] = binding["selector"].replace("method.DataChartService._execute_scoped,", "")
    elif mutation == "external-source-root":
        _leaf(catalog, "beichen.data_chart", "external-source-lifecycle")["root_binding"]["root_id"] = "WORKBENCH"
    elif mutation == "external-source-write-version":
        _leaf(catalog, "beichen.data_chart", "external-source-lifecycle")["format_descriptor"]["write_versions"] = [2]
    else:
        _leaf(catalog, "beichen.data_chart", "source-manifest")["format_descriptor"]["write_versions"] = [2]
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


def test_multimedia_catalog_binds_private_fixed_deadline_records_and_exact_materials() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    materials = _leaf(catalog, "beichen.multimedia", "materials")
    record = _leaf(catalog, "beichen.multimedia", "record")
    prefix = "runtime_state/beichen_hub/multimedia_cache/media_{id}/"
    constructors = ["s0247", "s0304", "s0305", "s0306"]
    assert materials["root_binding"] == {
        "root_id": "BEICHEN", "paths": [prefix + name for name in (
            "captions.txt", "frame-{hash}.png", "platform-video.media", "provided-captions.txt", "source.media", "stt-block.wav",
        )], "construction_sources": constructors,
    }
    assert record["root_binding"] == {
        "root_id": "BEICHEN", "paths": [prefix + "record.json", prefix + "record.tmp"],
        "construction_sources": constructors,
    }
    assert materials["parent"] == "record" and record["parent"] is None
    assert materials["dependencies"] == ["leaf:beichen.multimedia/record"]
    assert record["dependencies"] == []
    assert materials["format_descriptor"] == {"kind": "opaque_bytes"}
    assert record["format_descriptor"] == {"kind": "unversioned_codec"}
    assert materials["writer_bindings"] == materials["reader_bindings"] == ["s0305", "s0307"]
    assert record["writer_bindings"] == record["reader_bindings"] == ["s0304", "s0305"]
    for leaf in (materials, record):
        assert leaf["scope_binding"] == "identity_sidecar"
        assert leaf["codec_bindings"] == ["s0304", "s0305", "s0307", "s0308"]
        assert leaf["preservation"] == "pending_responsibility" and leaf["admission_status"] == "same_contract_only"
        assert leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    for identifier in ("s0247", "s0304", "s0305", "s0306", "s0307", "s0308"):
        binding = sources[identifier]
        assert "value" not in binding
        assert CHECKER.source_snapshot(ROOT / binding["path"], binding["selector"]) == {"sha256": binding["sha256"]}
    cache_tree = ast.parse((ROOT / sources["s0304"]["path"]).read_text(encoding="utf-8"))
    cache_class = next(node for node in cache_tree.body if isinstance(node, ast.ClassDef) and node.name == "MaterialCache")
    ttl = [node.value for node in cache_class.body if isinstance(node, ast.Assign)
           and any(isinstance(target, ast.Name) and target.id == "TTL_SECONDS" for target in node.targets)]
    assert len(ttl) == 1 and type(ast.literal_eval(ttl[0])) is int and ast.literal_eval(ttl[0]) == 600


@pytest.mark.parametrize("mutation", [
    "missing-owner", "raw-runtime-state", "unbounded-materials", "missing-record-temporary", "wrong-root", "wrong-scope",
    "wrong-parent", "missing-record-dependency", "invented-version", "relabelled-retention", "wrong-reader",
    "missing-constructor", "shrunk-cache-selector", "claimed-runtime-readback",
])
def test_multimedia_catalog_refuses_widened_paths_and_unreviewed_owner_contracts(mutation: str) -> None:
    catalog = _catalog()
    materials = _leaf(catalog, "beichen.multimedia", "materials")
    record = _leaf(catalog, "beichen.multimedia", "record")
    if mutation == "missing-owner":
        catalog["owners"] = [owner for owner in catalog["owners"] if owner["owner"] != "beichen.multimedia"]
    elif mutation == "raw-runtime-state":
        materials["root_binding"]["paths"] = ["runtime_state/{file}"]
    elif mutation == "unbounded-materials":
        materials["root_binding"]["paths"] = ["runtime_state/beichen_hub/multimedia_cache/{file}"]
    elif mutation == "missing-record-temporary":
        record["root_binding"]["paths"].remove("runtime_state/beichen_hub/multimedia_cache/media_{id}/record.tmp")
    elif mutation == "wrong-root":
        record["root_binding"]["root_id"] = "DATA"
    elif mutation == "wrong-scope":
        record["scope_binding"] = "data_root"
    elif mutation == "wrong-parent":
        materials["parent"] = None
    elif mutation == "missing-record-dependency":
        materials["dependencies"] = []
    elif mutation == "invented-version":
        record["format_descriptor"] = {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0304"],
        }
    elif mutation == "relabelled-retention":
        materials["preservation"] = "derived_with_authority"
    elif mutation == "wrong-reader":
        record["reader_bindings"] = ["s0307"]
    elif mutation == "missing-constructor":
        record["root_binding"]["construction_sources"].remove("s0247")
    elif mutation == "shrunk-cache-selector":
        next(binding for binding in catalog["source_bindings"] if binding["source_id"] == "s0304")["selector"] = (
            "python:items:method.MaterialCache.__init__")
    else:
        record["probe_binding"]["runtime_status"] = "runtime_verified"
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize(("source_id", "old", "new"), [
    ("s0247", "self.project_root / MATERIAL_CACHE_PATH", 'self.project_root / "other_media_cache"'),
    ("s0263", "relative_source = f'sources/{fingerprint}.json'", "relative_source = f'other/{fingerprint}.json'"),
    ("s0304", "TTL_SECONDS = 600", "TTL_SECONDS = 601"),
    ("s0304", '"actor": context.actor.model_dump(mode="json")', '"actor": "unbound"'),
    ("s0304", "if path.parent != self.root or re.fullmatch", "if path.parent != self.root and re.fullmatch"),
    ("s0304", 'record["expires_at"] <= self.clock()', 'record["expires_at"] < self.clock()'),
    ("s0305", 'path / "source.media"', 'path / "other.media"'),
    ("s0305", 'record["frames"][key] = {"frame_ref":', 'record["frames"][key] = {"other_frame_ref":'),
    ("s0306", "MediaRuntime.bundled_program_root(), cache_root,", 'MediaRuntime.bundled_program_root(), cache_root / "other",'),
    ("s0307", 'destination.open("xb")', 'destination.open("wb")'),
    ("s0307", "event.source != context.source", "event.source == context.source"),
    ("s0308", "result = result * 60 + float(part)", "result = result * 30 + float(part)"),
])
def test_media_catalog_finite_sources_detect_lifecycle_authority_path_and_codec_changes(
    tmp_path: Path, source_id: str, old: str, new: str,
) -> None:
    binding = next(source for source in _catalog()["source_bindings"] if source["source_id"] == source_id)
    original = (ROOT / binding["path"]).read_text(encoding="utf-8")
    changed = original.replace(old, new, 1)
    assert changed != original
    fixture = tmp_path / "owner.py"
    fixture.write_text(changed, encoding="utf-8")
    assert CHECKER.source_snapshot(fixture, binding["selector"])["sha256"] != binding["sha256"]


def _notebook_format(catalog: dict, path: str) -> dict:
    identifier, *fields = path.split("/")
    descriptor = _leaf(catalog, "yichen.notebook", identifier)["format_descriptor"]
    for name in fields:
        descriptor = next(field["descriptor"] for field in descriptor["fields"] if field["name"] == name)
    return descriptor


def test_office_catalog_separates_store_record_snapshot_portable_and_recovery_contracts() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    family = ("yichen.notebook", "sqlite", "notebook")
    assert CHECKER.current_rust_schema_version(CHECKER.NOTEBOOK_SCHEMA_PATH, "STORE_VERSION", "u16") == PERSISTENT_VERSIONS[family] == 2
    sqlite = _notebook_format(catalog, "sqlite")
    assert sqlite["read_versions"] == [1, 2] and sqlite["write_versions"] == [2]
    for path in ("office-record", "office-recovery-intent", "office-body-codecs/format_version",
                 "office-body-codecs/deck/snapshot_version", "office-body-codecs/workbook/snapshot_version",
                 "office-native-portable/format_version", "body-codecs/canvas", "body-codecs/page_unit",
                 "native-portable/document_version", "native-portable/version"):
        descriptor = _notebook_format(catalog, path)
        assert descriptor["read_versions"] == descriptor["write_versions"] == [1]
    assert _notebook_format(catalog, "office-body-codecs/workbook/engine_version")["write_versions"] == ["1.2.0"]
    assert _notebook_format(catalog, "office-body-codecs/deck/engine_version")["write_versions"] == ["1.0.0"]
    for identifier in ("document", "checkpoint", "operation-result", "template"):
        assert _notebook_format(catalog, identifier) == {"kind": "unversioned_codec"}
    portable = _leaf(catalog, "yichen.notebook", "office-native-portable")
    assert portable["root_binding"]["root_id"] == "USER_ORIGINALS"
    assert portable["root_binding"]["paths"] == ["{filename}"]
    assert [field["name"] for field in portable["format_descriptor"]["fields"]] == ["format", "format_version"]
    assert portable["dependencies"] == ["leaf:yichen.notebook/office-body-codecs"]
    assert _leaf(catalog, "yichen.notebook", "office-recovery-intent")["parent"] == "checkpoint"
    assert _leaf(catalog, "yichen.notebook", "checkpoint")["dependencies"] == ["leaf:yichen.notebook/office-record"]
    sources = {binding["source_id"]: binding for binding in catalog["source_bindings"]}
    assert sources["s0142"]["value"] == 2
    assert "fn.initialize_or_migrate_store" in sources["s0141"]["selector"]
    assert "fn.office_commit_fingerprint" in sources["s0141"]["selector"]
    assert "struct.NotebookRecoveryIntent" in sources["s0215"]["selector"]
    assert {identifier: sources[identifier]["path"] for identifier in ("s0236", "s0237", "s0238", "s0239", "s0240", "s0241")} == {
        "s0236": "crates/yichen-notebook/src/office_document.rs",
        "s0237": "apps/yichen-desktop-ui/src/tools/office/contracts/models.ts",
        "s0238": "apps/yichen-desktop-ui/src/tools/office/host/native-codec.ts",
        "s0239": "apps/yichen-desktop-ui/src/tools/office/host/raster-assets.ts",
        "s0240": "apps/yichen-desktop-ui/src/modules/notebook/office-record.ts",
        "s0241": "apps/yichen-desktop-ui/src/modules/notebook/office-repository.ts",
    }
    notebook = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.notebook")
    graph = {leaf["leaf_id"]: ([leaf["parent"]] if leaf["parent"] else []) +
        [dependency.removeprefix("leaf:yichen.notebook/") for dependency in leaf["dependencies"]
         if dependency.startswith("leaf:yichen.notebook/")] for leaf in notebook["leaves"]}
    def visit(identifier: str, ancestors: set[str]) -> None:
        assert identifier not in ancestors, "Office containment/dependency must not create a reverse cycle"
        for dependency in graph[identifier]:
            visit(dependency, ancestors | {identifier})
    for identifier in graph:
        visit(identifier, set())
    assert all(leaf["admission_status"] == "same_contract_only"
        and leaf["probe_binding"]["runtime_status"] == "not_runtime_verified" for leaf in notebook["leaves"])


@pytest.mark.parametrize("path", [
    "body-codecs/canvas", "body-codecs/page_unit", "native-portable/document_version", "native-portable/format",
    "native-portable/version", "office-record", "office-recovery-intent", "office-body-codecs/format",
    "office-body-codecs/format_version", "office-body-codecs/deck/engine_id", "office-body-codecs/deck/engine_version",
    "office-body-codecs/deck/snapshot_version", "office-body-codecs/workbook/engine_id",
    "office-body-codecs/workbook/engine_version", "office-body-codecs/workbook/snapshot_version",
    "office-native-portable/format", "office-native-portable/format_version",
])
def test_office_catalog_rejects_independent_version_relabels_even_with_unchanged_source_hashes(path: str) -> None:
    catalog = _catalog()
    descriptor = _notebook_format(catalog, path)
    current = descriptor["write_versions"][0]
    descriptor["read_versions"] = descriptor["write_versions"] = [current + 1 if type(current) is int else current + ".future"]
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="Notebook independent version sets"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize(("reads", "writes"), [([2], [2]), ([1, 2], [1]), ([1, 2], [1, 2]), ([1, 2, 3], [2])])
def test_office_catalog_rejects_hidden_store_conversion_or_future_version_claims(reads: list[int], writes: list[int]) -> None:
    catalog = _catalog()
    descriptor = _notebook_format(catalog, "sqlite")
    descriptor["read_versions"], descriptor["write_versions"] = reads, writes
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="Notebook independent version sets"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("mutation", [
    "record_missing", "body_missing", "portable_missing", "recovery_missing", "checkpoint_dependency",
    "operation_dependency", "record_root", "portable_root", "body_legacy_codec", "portable_record_wrapper",
    "raster_codec_missing", "source_missing", "source_selector_shrunk", "unversioned_receipt_as_one",
    "checkpoint_revision_as_version", "reverse_recovery_dependency",
])
def test_office_catalog_rejects_missing_sources_misbound_leaves_or_invented_payload_versions(mutation: str) -> None:
    catalog = _catalog()
    notebook = next(owner for owner in catalog["owners"] if owner["owner"] == "yichen.notebook")
    if mutation in {"record_missing", "body_missing", "portable_missing", "recovery_missing"}:
        missing = {"record_missing": "office-record", "body_missing": "office-body-codecs",
            "portable_missing": "office-native-portable", "recovery_missing": "office-recovery-intent"}[mutation]
        notebook["leaves"] = [leaf for leaf in notebook["leaves"] if leaf["leaf_id"] != missing]
    elif mutation in {"checkpoint_dependency", "operation_dependency"}:
        _leaf(catalog, "yichen.notebook", "checkpoint" if mutation == "checkpoint_dependency" else "operation-result")["dependencies"] = []
    elif mutation in {"record_root", "portable_root"}:
        _leaf(catalog, "yichen.notebook", "office-record" if mutation == "record_root" else "office-native-portable")["root_binding"]["root_id"] = "DATA"
    elif mutation == "body_legacy_codec":
        _leaf(catalog, "yichen.notebook", "office-body-codecs")["codec_bindings"] = ["s0144", "s0145"]
    elif mutation == "portable_record_wrapper":
        _leaf(catalog, "yichen.notebook", "office-native-portable")["format_descriptor"] = _notebook_format(catalog, "office-record")
    elif mutation == "raster_codec_missing":
        _leaf(catalog, "yichen.notebook", "office-body-codecs")["codec_bindings"].remove("s0239")
    elif mutation == "source_missing":
        catalog["source_bindings"] = [source for source in catalog["source_bindings"] if source["source_id"] != "s0241"]
    elif mutation == "source_selector_shrunk":
        next(source for source in catalog["source_bindings"] if source["source_id"] == "s0236")["selector"] = "rust:fn:validate_office_record"
    elif mutation in {"unversioned_receipt_as_one", "checkpoint_revision_as_version"}:
        identifier = "operation-result" if mutation == "unversioned_receipt_as_one" else "checkpoint"
        _leaf(catalog, "yichen.notebook", identifier)["format_descriptor"] = {
            "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0215"]}
    elif mutation == "reverse_recovery_dependency":
        _leaf(catalog, "yichen.notebook", "checkpoint")["dependencies"].append("leaf:yichen.notebook/office-recovery-intent")
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, old, new", [
    ("s0141", "ALTER TABLE checkpoints ADD COLUMN recovery_intent TEXT;", "ALTER TABLE checkpoints ADD COLUMN recovery_intent BLOB;"),
    ("s0141", '"fingerprintVersion":1', '"fingerprintVersion":2'),
    ("s0143", 'kind !== undefined && kind !== "paged" && kind !== "canvas"', "false"),
    ("s0215", "pub record_version: u16,", "pub record_version: u32,"),
    ("s0236", 'if value["recordVersion"] != 1', 'if value["recordVersion"] != 2'),
    ("s0237", "notes: string;", "notes: number;"),
    ("s0238", "JSON.stringify(document)", "JSON.stringify({ document })"),
    ("s0239", "asset.byteLength < 1", "asset.byteLength < 2"),
    ("s0240", "value.recordVersion !== 1", "value.recordVersion !== 2"),
    ("s0241", "version: 1,", "version: 2,"),
])
def test_office_catalog_detects_actual_codec_migration_and_recovery_drift_without_opening_an_owner(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == source_id)
    source = (ROOT / binding["path"]).read_text(encoding="utf-8")
    assert source.count(old) == 1
    path = tmp_path / ("codec" + Path(binding["path"]).suffix)
    path.write_text(source.replace(old, new), encoding="utf-8")
    if binding["selector"].startswith("typescript:"):
        changed = CHECKER.catalog_source_snapshots({"source_bindings": [dict(binding, path=path.name)]}, root=tmp_path)[source_id]
    else:
        changed = CHECKER.source_snapshot(path, binding["selector"])
    expected = {key: binding[key] for key in ("sha256", "value") if key in binding}
    assert changed != expected
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in catalog["source_bindings"]}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


def test_catalog_standard_container_declares_actual_plain_namespace_and_two_head_slots() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    container = _leaf(catalog, "yichen.component_user_data", "document-container")
    assert container["root_binding"]["paths"] == [
        "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/chunks/{hash}.bin",
        "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-0.json",
        "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-1.json",
    ]
    assert container["root_binding"]["root_id"] == "IDENTITY" and container["scope_binding"] == "instance"
    assert container["parent"] == "local-raw-files"
    assert container["dependencies"] == ["leaf:yichen.component_user_data/member-projection"]
    assert container["format_descriptor"] == {"kind": "integer", "read_versions": [1], "write_versions": [1],
        "source_bindings": ["s0153", "s0154", "s0279"]}
    assert container["codec_bindings"] == ["s0151", "s0153", "s0155", "s0277", "s0278", "s0279"]
    assert container["admission_status"] == "same_contract_only"
    assert container["probe_binding"]["runtime_status"] == "not_runtime_verified"
    source = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0155")
    assert source["path"] == "apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.ts"
    assert set(source["selector"].removeprefix("typescript:items:").split(",")) == {
        "ComponentUserDataTool", "DocumentStoreEntry", "authorizedTools", "componentUserDataDocumentRelativePath",
        "createComponentUserDataDocumentStore", "documentStores", "requireStandardComponentUserDataTool",
        "resolveComponentUserDataDocumentOperation", "withComponentUserDataDocumentOperation",
    }


@pytest.mark.parametrize("mutation", [
    "head_a", "head_b", "hardcoded_namespace", "hashed_namespace", "plain_instance", "root", "scope",
    "version_relabel", "future_writer", "legacy_and_current_paths",
])
def test_catalog_standard_container_rejects_invented_old_paths_or_migration_claims(mutation: str) -> None:
    catalog = _catalog()
    leaf = _leaf(catalog, "yichen.component_user_data", "document-container")
    paths = leaf["root_binding"]["paths"]
    if mutation == "head_a":
        paths[1] = paths[1].replace("head-0.json", "head-a.json")
    elif mutation == "head_b":
        paths[2] = paths[2].replace("head-1.json", "head-b.json")
    elif mutation == "hardcoded_namespace":
        leaf["root_binding"]["paths"] = [path.replace("{namespace}", "reading-session-v1") for path in paths]
    elif mutation == "hashed_namespace":
        leaf["root_binding"]["paths"] = [path.replace("{namespace}", "{namespace_digest}") for path in paths]
    elif mutation == "plain_instance":
        leaf["root_binding"]["paths"] = [path.replace("i-{instance_digest}", "{id}") for path in paths]
    elif mutation == "root":
        leaf["root_binding"]["root_id"] = "USER_ORIGINALS"
    elif mutation == "scope":
        leaf["scope_binding"] = "member_projection"
    elif mutation == "version_relabel":
        leaf["format_descriptor"]["read_versions"] = leaf["format_descriptor"]["write_versions"] = [2]
    elif mutation == "future_writer":
        leaf["format_descriptor"]["read_versions"], leaf["format_descriptor"]["write_versions"] = [1, 2], [2]
    elif mutation == "legacy_and_current_paths":
        leaf["root_binding"]["paths"] = sorted(paths + [
            "component-user-data/{component}/instances/i-{instance_digest}/reading-session-v1/head-a.json"])
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("path", [
    "other/{namespace}/head-0.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/other.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/{namespace}/head-0.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace}/head-a.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace_digest}/head-0.json",
    "component-user-data/{component}/instances/i-{instance_digest}/{namespace_sha256}/head-0.json",
    "component-user-data/{component}/instances/{id}/{namespace}/head-0.json",
])
def test_catalog_standard_container_namespace_slot_cannot_expand_other_paths_or_hashes(path: str) -> None:
    assert not CHECKER._catalog_path(path)


def test_catalog_schedule_prefix_slot_names_only_the_original_retained_archive() -> None:
    exact = 'conversation_framework/schedule_occurrences/v1/{owner_sha256}/{prefix}/{id}.json'
    assert CHECKER._catalog_path(exact)
    assert not CHECKER._catalog_path(exact.replace('/v1/', '/v2/'))
    assert not CHECKER._catalog_path('conversation_framework/{prefix}/other.json')


def test_catalog_declares_current_task_owner_and_preserves_legacy_reports_without_writer() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    root = next(root for root in catalog["roots"] if root["root_id"] == "WORKBENCH")
    assert root["backup_scope"] == "whole_data"
    journal, artifacts, legacy = (_leaf(catalog, "yichen.llm_workbench", identifier) for identifier in
                                  ("business-history", "current-artifacts", "legacy-final-ledger"))
    assert journal["root_binding"]["paths"] == ["v2_kernel/business-history/{hash}.jsonl"]
    assert journal["preservation"] == artifacts["preservation"] == "pending_responsibility"
    assert artifacts["root_binding"]["paths"] == [
        "v2_kernel/current-artifacts/materialized-{id}.bin",
        "v2_kernel/current-artifacts/{owner_sha256}-{hash}.bin",
    ]
    assert legacy["root_binding"]["paths"] == [
        "v2_kernel/final_ledger/receipts/{hash}/terminal_report/receipt.json",
        "v2_kernel/final_ledger/{hash}.json",
    ]
    assert legacy["preservation"] == "historical_readonly"
    assert legacy["writer_bindings"] == []
    assert {
        field["name"]: field["descriptor"]["read_versions"] for field in legacy["format_descriptor"]["fields"]
    } == {"final_record": ["2.0"], "report_receipt": ["terminal-report-receipt.v1"]}
    journal["root_binding"]["paths"] = ["v2_kernel/business-history/{id}.jsonl"]
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="audited owner/leaf"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("missing", [
    "createComponentUserDataDocumentStore", "requireStandardComponentUserDataTool", "componentUserDataDocumentRelativePath",
    "resolveComponentUserDataDocumentOperation", "withComponentUserDataDocumentOperation", "documentStores", "authorizedTools",
])
def test_catalog_standard_container_cannot_omit_registered_owner_or_facade_sources(missing: str) -> None:
    catalog = _catalog()
    source = next(source for source in catalog["source_bindings"] if source["source_id"] == "s0155")
    names = source["selector"].removeprefix("typescript:items:").split(",")
    names.remove(missing)
    source["selector"] = "typescript:items:" + ",".join(names)
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="audited producer footprint"):
        CHECKER.validate_catalog_coverage(catalog)


def test_catalog_source_session_binds_actual_office_original_file_owner_not_durable_drafts() -> None:
    catalog = _catalog()
    CHECKER.validate_persistent_catalog(catalog)
    CHECKER.validate_catalog_coverage(catalog)
    leaf = _leaf(catalog, "yichen.notebook", "source-session")
    assert leaf["root_binding"] == {"root_id": "USER_ORIGINALS", "paths": ["{filename}"], "construction_sources": ["s0147"]}
    assert leaf["parent"] is None
    assert leaf["dependencies"] == ["leaf:yichen.notebook/native-portable", "leaf:yichen.notebook/office-native-portable"]
    assert leaf["format_descriptor"] == {"kind": "external_format",
        "name": "DOCX/PDF/XLSX/PPTX/ycnote/ycoffice; source owner lease-CAS; PPTX read/copy only"}
    assert leaf["codec_bindings"] == ["s0147", "s0238", "s0240", "s0242"]
    assert leaf["admission_status"] == "same_contract_only" and leaf["probe_binding"]["runtime_status"] == "not_runtime_verified"
    assert "hot state only" in leaf["probe_binding"]["gap"] and "no cross-process recovery" in leaf["probe_binding"]["gap"]
    sources = {source["source_id"]: source for source in catalog["source_bindings"]}
    assert "openNotebookSource" in sources["s0147"]["selector"] and "closeNotebookSource" in sources["s0147"]["selector"]
    assert sources["s0242"]["path"] == "apps/yichen-desktop-ui/src/modules/notebook/office-source.ts"
    assert sources["s0242"]["selector"] == "typescript:items:NotebookOfficeSource,NotebookOfficeSourceFormat,PendingSource,PreparedSource"


@pytest.mark.parametrize("mutation", ["office_dependency", "actual_source", "forward_only", "durable_session_version", "pptx_roundtrip"])
def test_catalog_source_session_rejects_incomplete_owner_binding_or_durable_and_pptx_claims(mutation: str) -> None:
    catalog = _catalog()
    leaf = _leaf(catalog, "yichen.notebook", "source-session")
    if mutation == "office_dependency":
        leaf["dependencies"].remove("leaf:yichen.notebook/office-native-portable")
    elif mutation == "actual_source":
        leaf["codec_bindings"].remove("s0242")
    elif mutation == "forward_only":
        next(source for source in catalog["source_bindings"] if source["source_id"] == "s0147")["selector"] = "typescript:declaration:exportNotebookBytes"
    elif mutation == "durable_session_version":
        leaf["format_descriptor"] = {"kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s0242"]}
    elif mutation == "pptx_roundtrip":
        leaf["format_descriptor"]["name"] = "PPTX source roundtrip with cross-process Office draft recovery"
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("source_id, old, new", [
    ("s0147", 'detection.format === "native_office" || detection.format === "xlsx" || detection.format === "pptx"',
        'detection.format === "native_office" || detection.format === "xlsx" || detection.format === "pdf"'),
    ("s0242", "checkpoint: unsupported, loadCheckpoint: unsupported, clearCheckpoint: unsupported,",
        "checkpoint: async () => {}, loadCheckpoint: unsupported, clearCheckpoint: unsupported,"),
    ("s0242", 'if (this.format !== "xlsx" || document.kind !== "workbook")', 'if (this.format !== "pptx" || document.kind !== "deck")'),
    ("s0155", "return entry.root;", "return Promise.resolve(namespace);"),
    ("s0155", "runUserDataDocumentStoreOperation(entry.store, port, work)", "runUserDataDocumentStoreOperation(createUserDataDocumentStore(port), port, work)"),
    ("s0155", 'assertComponentStandardToolFeature(authorization, "user_data.list");', "void authorization;"),
])
def test_catalog_source_session_and_standard_container_detect_actual_source_authority_drift(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == source_id)
    source = (ROOT / binding["path"]).read_text(encoding="utf-8")
    assert source.count(old) == 1
    path = tmp_path / "codec.ts"
    path.write_text(source.replace(old, new), encoding="utf-8")
    changed = CHECKER.catalog_source_snapshots({"source_bindings": [dict(binding, path=path.name)]}, root=tmp_path)[source_id]
    assert changed != {"sha256": binding["sha256"]}
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in catalog["source_bindings"]}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    monkeypatch.setattr(CHECKER, "uncomposed_codec_admission_failures", lambda _: [])
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


@pytest.mark.parametrize("mutation", [
    "owner_missing", "leaf_missing", "duplicate", "reordered", "parent", "cycle", "root", "root_path", "scope",
    "secret_dependency", "profile_dependency", "source_path", "source_selector", "source_misbound", "unknown_leaf_field",
    "unknown_descriptor_field", "boolean", "integer_for_string", "missing_21", "unversioned_as_one", "nested_body_missing", "admission",
])
def test_persistent_catalog_rejects_incomplete_misbound_or_coerced_declarations(mutation: str) -> None:
    reference = _catalog()
    catalog = json.loads(json.dumps(reference))
    first = catalog["owners"][0]["leaves"][0]
    if mutation == "owner_missing":
        catalog["owners"].pop()
    elif mutation == "leaf_missing":
        catalog["owners"][0]["leaves"].pop()
    elif mutation == "duplicate":
        catalog["owners"][0]["leaves"].append(dict(first))
    elif mutation == "reordered":
        catalog["owners"].reverse()
    elif mutation == "parent":
        first["parent"] = "missing"
    elif mutation == "cycle":
        first["parent"] = first["leaf_id"]
    elif mutation == "root":
        first["root_binding"]["root_id"] = "DATA"
    elif mutation == "root_path":
        first["root_binding"]["paths"] = ["other.json"]
    elif mutation == "scope":
        first["scope_binding"] = "member_projection"
    elif mutation == "secret_dependency":
        _leaf(catalog, "yichen.identity", "formal-package")["dependencies"] = []
    elif mutation == "profile_dependency":
        _leaf(catalog, "yichen.pixel_room", "pixel-assets")["dependencies"] = []
    elif mutation == "source_path":
        catalog["source_bindings"][0]["path"] = "data/private.json"
    elif mutation == "source_selector":
        catalog["source_bindings"][0]["selector"] = "rust:guess:SCHEMA"
    elif mutation == "source_misbound":
        first["codec_bindings"] = [catalog["source_bindings"][-1]["source_id"]]
    elif mutation == "unknown_leaf_field":
        first["unexpected"] = True
    elif mutation == "unknown_descriptor_field":
        first["format_descriptor"]["unexpected"] = True
    elif mutation == "boolean":
        catalog["schema_version"] = True
    elif mutation == "integer_for_string":
        _leaf(catalog, "yichen.llm_workbench", "transactions")["format_descriptor"]["read_versions"] = [20, 21]
    elif mutation == "missing_21":
        descriptor = _leaf(catalog, "yichen.llm_workbench", "transactions")["format_descriptor"]
        descriptor["read_versions"] = descriptor["write_versions"] = ["2.0"]
    elif mutation == "unversioned_as_one":
        target = _leaf(catalog, "beichen.memes", "catalog-and-json")
        target["format_descriptor"] = {"kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": target["codec_bindings"]}
    elif mutation == "nested_body_missing":
        _leaf(catalog, "yichen.notebook", "body-codecs")["format_descriptor"]["fields"].pop()
    elif mutation == "admission":
        _leaf(catalog, "beichen.settings", "vision")["admission_status"] = "same_contract_only"
    else:
        raise AssertionError(mutation)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog, reference=reference)
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("binding", [
    "writer_bindings", "reader_bindings", "codec_bindings", "probe_readers", "integer_format", "literal_format", "nested_format", "leaf_root_sources",
])
def test_catalog_rejects_cross_leaf_source_binding_swaps_in_reference_and_producer(binding: str) -> None:
    reference = _catalog()
    catalog = json.loads(json.dumps(reference))
    first = _leaf(catalog, "beichen.formal_artifact", "lifecycle")
    second = _leaf(catalog, "beichen.formal_artifact", "tool-results")
    if binding == "leaf_root_sources":
        first, second = first["root_binding"], second["root_binding"]
        field = "construction_sources"
    elif binding == "probe_readers":
        first, second = first["probe_binding"], second["probe_binding"]
        field = "reader_bindings"
    elif binding.endswith("_format"):
        if binding == "literal_format":
            first = _leaf(catalog, "beichen.experience", "shutdown-proof")
            second = _leaf(catalog, "beichen.settings", "napcat")
        elif binding == "nested_format":
            first = _leaf(catalog, "yichen.notebook", "body-codecs")
        first, second = first["format_descriptor"], second["format_descriptor"]
        if binding == "nested_format":
            first = first["fields"][0]["descriptor"]
        field = "source_bindings"
    else:
        field = binding
    assert first[field] != second[field]
    first[field], second[field] = second[field], first[field]
    assert catalog["source_bindings"] == reference["source_bindings"]
    # Swapping legal references preserves global coverage; only the leaf mapping is wrong.
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="leaf source binding mismatch|root, parent"):
        CHECKER.validate_persistent_catalog(catalog, reference=reference)
    with pytest.raises(ValueError, match="owner/leaf/root/codec footprint"):
        CHECKER.validate_catalog_coverage(catalog)


@pytest.mark.parametrize("mutation", ["root_template", "root_sources", "preservation"])
def test_catalog_rejects_root_or_preservation_drift_in_reference_and_producer(mutation: str) -> None:
    reference = _catalog()
    catalog = json.loads(json.dumps(reference))
    if mutation == "root_template":
        catalog["roots"][0]["path_template"] = "other-controlled-root"
    elif mutation == "root_sources":
        first, second = catalog["roots"][:2]
        assert first["construction_sources"] != second["construction_sources"]
        first["construction_sources"], second["construction_sources"] = second["construction_sources"], first["construction_sources"]
    else:
        catalog["owners"][0]["leaves"][0]["preservation"] = "historical_readonly"
    assert catalog["source_bindings"] == reference["source_bindings"]
    CHECKER.validate_persistent_catalog(catalog)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog, reference=reference)
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_catalog_coverage(catalog)


def test_persistent_catalog_detects_codec_drift_without_opening_an_owner(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    catalog = _catalog()
    actual = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
              for source in catalog["source_bindings"]}
    identifier = _leaf(catalog, "yichen.notebook", "body-codecs")["codec_bindings"][0]
    actual[identifier]["sha256"] = "0" * 64
    path = tmp_path / "catalog.json"
    path.write_text(json.dumps(catalog), encoding="utf-8")
    monkeypatch.setattr(CHECKER, "PERSISTENT_CATALOG_PATH", path)
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: actual)
    failure = CHECKER.persistent_catalog_failures()
    assert len(failure) == 1 and "source codec changed" in failure[0]


@pytest.mark.parametrize("source_id, old, new", [
    ("s0233", "pub expires_at_unix_ms: u64,", "pub expires_at_unix_ms: u64,\n    pub retained: bool,"),
    ("s0187", "[person_id, device_id, workspace_id, account_name]", "[device_id, person_id, workspace_id, account_name]"),
])
def test_account_grant_catalog_detects_typed_codec_or_owner_reference_drift_without_os_access(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, source_id: str, old: str, new: str,
) -> None:
    catalog = _catalog()
    binding = next(source for source in catalog["source_bindings"] if source["source_id"] == source_id)
    source = (ROOT / binding["path"]).read_text(encoding="utf-8")
    assert source.count(old) == 1
    path = tmp_path / "account.rs"
    path.write_text(source, encoding="utf-8")
    expected = {key: binding[key] for key in ("sha256", "value") if key in binding}
    assert CHECKER.source_snapshot(path, binding["selector"]) == expected
    path.write_text(source.replace(old, new), encoding="utf-8")
    changed = CHECKER.source_snapshot(path, binding["selector"])
    assert changed != expected
    snapshots = {source["source_id"]: {key: source[key] for key in ("sha256", "value") if key in source}
                 for source in catalog["source_bindings"]}
    snapshots[source_id] = changed
    monkeypatch.setattr(CHECKER, "catalog_source_snapshots", lambda _: snapshots)
    failures = CHECKER.persistent_catalog_failures()
    assert len(failures) == 1 and f"source codec changed: {source_id}" in failures[0]


def test_finite_rust_codec_selector_preserves_serde_fields_and_ignores_fake_declarations(tmp_path: Path) -> None:
    path = tmp_path / "codec.rs"
    source = '''const EXAMPLE: &[u8] = br#"struct State { fake: u32 }"#;
// struct State { fake: bool }
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State { value: String }
'''
    path.write_text(source, encoding="utf-8")
    before = CHECKER.source_snapshot(path, "rust:struct:State")
    path.write_text(source.replace("deny_unknown_fields", "default"), encoding="utf-8")
    assert CHECKER.source_snapshot(path, "rust:struct:State") != before
    with pytest.raises(ValueError):
        CHECKER.source_snapshot(path, "rust:guess:State")
    with pytest.raises(ValueError):
        CHECKER.source_snapshot(path, "rust:struct:Absent")


def test_finite_rust_selector_binds_included_ddl_instead_of_only_its_filename(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(CHECKER, "ROOT", tmp_path)
    directory = tmp_path / "crates/codec"
    directory.mkdir(parents=True)
    path = directory / "codec.rs"
    ddl = directory / "schema.sql"
    path.write_text('fn initialize() { execute(include_str!("schema.sql")); }', encoding="utf-8")
    ddl.write_text("CREATE TABLE state(value TEXT);", encoding="utf-8")
    before = CHECKER.source_snapshot(path, "rust:fn:initialize")
    ddl.write_text("CREATE TABLE state(value TEXT, retained TEXT);", encoding="utf-8")
    assert CHECKER.source_snapshot(path, "rust:fn:initialize") != before
    (tmp_path / "data").mkdir()
    private = tmp_path / "data/private.sql"
    private.write_bytes(b"synthetic user material, not a release source")
    path.write_text('fn initialize() { execute(include_str!("../../data/private.sql")); }', encoding="utf-8")
    with pytest.raises(ValueError, match="explicit workspace SQL source"):
        CHECKER.source_snapshot(path, "rust:fn:initialize")
    assert private.read_bytes() == b"synthetic user material, not a release source"


def test_short_slot_projection_binds_only_the_two_audited_json_sources(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(CHECKER, "ROOT", tmp_path)
    module = tmp_path / CHECKER.REVIEWED_SHORT_SLOT_MODULE
    module.parent.mkdir(parents=True)
    architecture = tmp_path / "architecture"
    architecture.mkdir()
    registries = sorted(CHECKER.REVIEWED_SHORT_SLOT_INCLUDES)
    for relative in registries:
        (architecture / Path(relative).name).write_text("{}", encoding="utf-8")
    source = "\n".join(f'const SOURCE_{i}: &str = include_str!("{relative}");' for i, relative in enumerate(registries))
    module.write_text(source, encoding="utf-8")
    before = CHECKER.source_snapshot(module, "rust:module")
    for relative in registries:
        registry = architecture / Path(relative).name
        registry.write_text('{"changed":true}', encoding="utf-8")
        assert CHECKER.source_snapshot(module, "rust:module") != before
        registry.write_text("{}", encoding="utf-8")
    unrelated_module = module.with_name("unrelated.rs")
    unrelated_module.write_text(source, encoding="utf-8")
    with pytest.raises(ValueError, match="explicit workspace SQL source"):
        CHECKER.source_snapshot(unrelated_module, "rust:module")
    (architecture / "unrelated.json").write_text("{}", encoding="utf-8")
    module.write_text(source.replace(registries[0], "../../../../architecture/unrelated.json"), encoding="utf-8")
    with pytest.raises(ValueError, match="explicit workspace SQL source"):
        CHECKER.source_snapshot(module, "rust:module")


def test_python_codec_ast_preserves_literal_sets_and_fails_closed_on_guessed_selectors(tmp_path: Path) -> None:
    path = tmp_path / "codec.py"
    path.write_text('from typing import Literal\nSCHEMA = "2.0"\nclass Transaction:\n    schema_version: Literal["2.0", "2.1"]\n', encoding="utf-8")
    assert CHECKER.source_snapshot(path, "python:assignment:SCHEMA")["value"] == "2.0"
    assert CHECKER.source_snapshot(path, "python:literal-field:Transaction.schema_version")["value"] == ["2.0", "2.1"]
    with pytest.raises(ValueError):
        CHECKER.source_snapshot(path, "python:guess:SCHEMA")
    with pytest.raises(ValueError):
        CHECKER.source_snapshot(path, "python:items:class.Fake")


def test_typescript_codec_ast_binds_typed_body_separately_from_unchanged_version(tmp_path: Path) -> None:
    path = tmp_path / "codec.ts"
    source = 'export const VERSION = 1;\nexport type Body = { value: string };\n'
    path.write_text(source, encoding="utf-8")
    catalog = {"source_bindings": [{"source_id": "body", "path": "codec.ts", "selector": "typescript:declaration:Body"},
                                   {"source_id": "version", "path": "codec.ts", "selector": "typescript:literal:VERSION"}]}
    before = CHECKER.catalog_source_snapshots(catalog, root=tmp_path)
    path.write_text(source.replace("value: string", "value: string; retained: boolean"), encoding="utf-8")
    after = CHECKER.catalog_source_snapshots(catalog, root=tmp_path)
    assert before["version"] == after["version"] and before["body"] != after["body"]


def test_finite_rust_codec_binds_referenced_constants_not_unrelated_feature_labels(tmp_path: Path) -> None:
    path = tmp_path / "codec.rs"
    source = 'const AAD: &str = "v1"; const LABEL: &str = "old label"; fn encode<const N: usize>() { consume(AAD); }'
    path.write_text(source, encoding="utf-8")
    before = CHECKER.source_snapshot(path, "rust:fn:encode")
    path.write_text(source.replace("old label", "new label"), encoding="utf-8")
    assert CHECKER.source_snapshot(path, "rust:fn:encode") == before
    path.write_text(source.replace('"v1"', '"v2"'), encoding="utf-8")
    assert CHECKER.source_snapshot(path, "rust:fn:encode") != before


def test_python_codec_binds_immutable_dependencies_and_never_coerces_boolean_versions(tmp_path: Path) -> None:
    path = tmp_path / "codec.py"
    source = 'FORMAT = "v1"\nLABEL = "old label"\ndef encode(value):\n    return {"format": FORMAT, "value": value}\n'
    path.write_text(source, encoding="utf-8")
    before = CHECKER.source_snapshot(path, "python:function:encode")
    path.write_text(source.replace("old label", "new label"), encoding="utf-8")
    assert CHECKER.source_snapshot(path, "python:function:encode") == before
    path.write_text(source.replace('"v1"', '"v2"'), encoding="utf-8")
    assert CHECKER.source_snapshot(path, "python:function:encode") != before
    path.write_text("VERSION = True\n", encoding="utf-8")
    with pytest.raises(ValueError, match="typed string or positive u32"):
        CHECKER.source_snapshot(path, "python:assignment:VERSION")
    path.write_text("VERSION = 1\nVERSION += 1\n", encoding="utf-8")
    with pytest.raises(ValueError, match="one actual assignment"):
        CHECKER.source_snapshot(path, "python:assignment:VERSION")


def test_typescript_codec_binds_immutable_dependencies_without_expanding_to_the_module(tmp_path: Path) -> None:
    path = tmp_path / "codec.ts"
    source = 'const FORMAT = "v1"; const LABEL = "old label"; export function encode() { return { format: FORMAT }; }'
    path.write_text(source, encoding="utf-8")
    catalog = {"source_bindings": [{"source_id": "codec", "path": "codec.ts", "selector": "typescript:declaration:encode"}]}
    before = CHECKER.catalog_source_snapshots(catalog, root=tmp_path)
    path.write_text(source.replace("old label", "new label"), encoding="utf-8")
    assert CHECKER.catalog_source_snapshots(catalog, root=tmp_path) == before
    path.write_text(source.replace('"v1"', '"v2"'), encoding="utf-8")
    assert CHECKER.catalog_source_snapshots(catalog, root=tmp_path) != before


@pytest.mark.parametrize("source", [
    "VisionControlSettingsStore().save(settings)",
    "from .tools.vision_control.settings import VisionControlSettingsStore as Store\nStore().save(settings)",
    "module.VisionControlSettingsStore(path).save(settings)",
    'getattr(module, "VisionControlSettingsStore")(path)',
])
def test_not_composed_vision_blocks_new_reachable_tool_local_writer(tmp_path: Path, source: str) -> None:
    production = tmp_path / "core/beichen_hub"
    production.mkdir(parents=True)
    (production / "new_composition.py").write_text(source, encoding="utf-8")
    failures = CHECKER.uncomposed_codec_admission_failures(_catalog(), source_root=tmp_path)
    assert len(failures) == 1 and "not_composed" in failures[0] and "new_composition.py" in failures[0]


def test_current_vision_exclusion_has_no_reachable_production_reference() -> None:
    assert CHECKER.uncomposed_codec_admission_failures(_catalog()) == []


def test_catalog_text_bounds_match_native_utf8_bytes_not_character_count() -> None:
    catalog = _catalog()
    catalog["owners"][0]["leaves"][0]["probe_binding"]["gap"] = "\u754c" * 200
    with pytest.raises(ValueError, match="persistent catalog"):
        CHECKER.validate_persistent_catalog(catalog)
