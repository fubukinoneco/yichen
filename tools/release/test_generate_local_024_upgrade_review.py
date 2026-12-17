from copy import deepcopy
from hashlib import sha256
import json

import pytest

from tools.release import generate_local_024_upgrade_review as gate
from tools.release.release_provenance import digest as snapshot_digest


@pytest.mark.skipif(not gate.SOURCE_MANIFEST.is_file(), reason="W23T03 program controls not retained here")
def test_real_predecessor_snapshot_binds_legacy_migration_bytes():
    old, source_rows = gate.load_source(gate.SOURCE_MANIFEST)
    current = gate.project_support(gate.ROOT)
    versions = gate.postgres_contract(old, current)
    assert versions[gate.PG_OWNER] == 8 and versions[gate.SERVER_OWNER] == 37
    result = gate.migration_proof(source_rows, gate.ROOT)
    assert len(result["legacy_migrations"]) == 6
    assert len(result["reviewed_migration_inputs"]) == 3


@pytest.mark.skipif(not (gate.SOURCE_TREE / gate.SERVER_STORE).is_file() or not gate.SOURCE_MANIFEST.is_file(),
                    reason="W23T03 retained source tree and program controls required")
def test_real_w23t03_server_sql_prefix_and_hooks_are_unchanged():
    _, source_rows = gate.load_source(gate.SOURCE_MANIFEST)
    result = gate.server_migration_proof(source_rows, gate.SOURCE_TREE, gate.ROOT)
    assert len(result["legacy_included_sql"]) == 6
    assert result["w23t03_owner_input"] == source_rows[gate.SERVER_STORE]
    assert result["new_sql"]["sha256"] == gate.SERVER_SQL_SHA256


def pg_pair():
    old = {
        gate.PG_MATRIX: {
            "schema_version": 1,
            "database_scopes": {"workspace": {"minimum_readable": 0, "modules": [
                {"module": gate.PG_OWNER, "target_version": 6},
                {"module": "yichen.localfiles", "target_version": 20},
                {"module": gate.SERVER_OWNER, "target_version": 36},
            ]}},
        },
        gate.SIDECAR_MATRIX: {"schema_version": 2, "families": [
            {"owner": "test", "engine": "sqlite", "schema_name": "test", "target_version": 1},
        ]},
    }
    new = deepcopy(old)
    modules = new[gate.PG_MATRIX]["database_scopes"]["workspace"]["modules"]
    modules[0]["target_version"] = 8
    modules[2]["target_version"] = 37
    return old, new


def test_only_the_two_reviewed_pg_changes_and_exact_sidecar_contract_are_allowed():
    old, new = pg_pair()
    assert gate.postgres_contract(old, new) == {gate.PG_OWNER: 8, "yichen.localfiles": 20, gate.SERVER_OWNER: 37}
    changed = deepcopy(new)
    changed[gate.PG_MATRIX]["database_scopes"]["workspace"]["modules"][1]["target_version"] = 21
    with pytest.raises(ValueError, match="exact workspace formal"):
        gate.postgres_contract(old, changed)
    changed = deepcopy(new)
    changed[gate.PG_MATRIX]["database_scopes"]["workspace"]["minimum_readable"] = False
    with pytest.raises(ValueError, match="exact workspace formal"):
        gate.postgres_contract(old, changed)
    changed = deepcopy(new)
    changed[gate.PG_MATRIX]["database_scopes"]["workspace"]["modules"][2]["target_version"] = 36
    with pytest.raises(ValueError, match="server V36 -> V37"):
        gate.postgres_contract(old, changed)
    changed = deepcopy(new)
    changed[gate.SIDECAR_MATRIX]["families"][0]["target_version"] = 2
    with pytest.raises(ValueError, match="sidecar family"):
        gate.postgres_contract(old, changed)


def test_private_design_requires_an_addition_without_replacing_predecessor_state():
    directory = {"leaf_id": "directory-and-permissions", "root_binding": {
        "root_id": "WORKBENCH", "paths": ["conversation_framework/directory.json"],
    }, "format_descriptor": {"read_versions": [1], "write_versions": [1]}}
    old = {"roots": [{"root_id": "WORKBENCH", "backup_scope": "whole_data"}], "owners": [
        {"owner": "yichen.conversation_framework", "leaves": [directory]},
    ]}
    gate.validate_design_document_addition(old, old)  # The archived review's shape remains valid.
    new = deepcopy(old)
    new_dir = new["owners"][0]["leaves"][0]
    new_dir["format_descriptor"]["read_versions"].append(2)
    design = {"leaf_id": "design-documents", "root_binding": {
        "root_id": "WORKBENCH", "paths": ["conversation_framework/design_documents/documents-v1.sqlite3"],
    }}
    new["owners"][0]["leaves"].append(design)
    gate.validate_design_document_addition(old, new)
    with pytest.raises(ValueError, match="new leaf, not a replacement"):
        gate.validate_design_document_addition(new, new)
    relocated = deepcopy(new)
    relocated["roots"][0]["backup_scope"] = "external_preserve"
    with pytest.raises(ValueError, match="unchanged Workbench backup root"):
        gate.validate_design_document_addition(old, relocated)
    new_dir["format_descriptor"]["read_versions"] = [2]
    with pytest.raises(ValueError, match="predecessor session directory readable"):
        gate.validate_design_document_addition(old, new)


def test_byte_bound_legacy_sql_and_reviewed_registration(tmp_path, monkeypatch):
    legacy, new = "legacy.sql", "new.sql"
    (tmp_path / legacy).write_bytes(b"old\n")
    (tmp_path / new).write_bytes(b"add\n")
    archived = {legacy: gate.file_row(tmp_path, legacy)}
    monkeypatch.setattr(gate, "LEGACY_SQL", (legacy,))
    monkeypatch.setattr(gate, "REVIEWED_MIGRATION_INPUTS", {new: sha256(b"add\n").hexdigest()})
    assert gate.migration_proof(archived, tmp_path)["legacy_migrations"] == [archived[legacy]]
    (tmp_path / legacy).write_bytes(b"BAD\n")
    with pytest.raises(ValueError, match="prefix differs"):
        gate.migration_proof(archived, tmp_path)
    (tmp_path / legacy).write_bytes(b"old\n")
    (tmp_path / new).write_bytes(b"BAD\n")
    with pytest.raises(ValueError, match="registration or SQL changed"):
        gate.migration_proof(archived, tmp_path)


@pytest.fixture
def server_trees(tmp_path, monkeypatch):
    old, new = (tmp_path / name for name in ("old", "new"))
    legacy_file = gate.SERVER_DIR + "legacy_migration.sql"
    v37_sql = b"CREATE TABLE publication_parts (id bigint PRIMARY KEY);\n"
    monkeypatch.setattr(gate, "SERVER_SQL_SHA256", sha256(v37_sql).hexdigest())
    for target, (root, unrelated) in enumerate(((old, 1), (new, 2))):
        store = root / gate.SERVER_STORE
        store.parent.mkdir(parents=True)
        # Inline text, include via const, direct include, and a historical apply hook.
        definitions = [
            'MigrationDefinition::new(1, INLINE_SQL)?',
            'MigrationDefinition::new(2, FILE_SQL)?',
            'MigrationDefinition::new(3, include_str!("legacy_migration.sql"))?',
            *(f'MigrationDefinition::new({version}, "SELECT {version};")?' for version in range(4, 37)),
        ]
        if target:
            definitions.append('MigrationDefinition::new(37, include_str!("conversation_publication_parts_migration.sql"))?')
        store.write_text(
            'const INLINE_SQL: &str = r#"SELECT 10;"#;\n'
            'const FILE_SQL: &str = include_str!("legacy_migration.sql");\n'
            'const HOOK_SQL: &str = "SELECT 90;";\n'
            'fn server_migration_set() {\n'
            'MigrationSet::new(MigrationModuleId::new("yichen.server")?, vec![\n'
            + ",\n".join(definitions)
            + '\n])?.with_apply_hooks(vec![MigrationApplyHook::new(1, HOOK_SQL)?])\n}\n'
            + f'fn unrelated() -> usize {{ {unrelated} }}\n',
            encoding="utf-8",
        )
        (root / legacy_file).write_bytes(b"SELECT 200;\n")
    (new / gate.SERVER_SQL).write_bytes(v37_sql)
    rows = {name: gate.file_row(old, name) for name in (gate.SERVER_STORE, legacy_file)}
    return old, new, legacy_file, rows


def test_server_projection_ignores_unrelated_owner_code(server_trees):
    old, new, legacy_file, source_rows = server_trees
    proof = gate.server_migration_proof(source_rows, old, new)
    assert proof["legacy_included_sql"] == [source_rows[legacy_file]]
    assert gate.is_sha(proof["legacy_registration_sha256"])


@pytest.mark.parametrize("before,after,error", [
    ("SELECT 10;", "SELECT 11;", "V1-V36 inline SQL"),
    ("SELECT 90;", "SELECT 91;", "V1-V36 inline SQL"),
    ("MigrationDefinition::new(4, ", "MigrationDefinition::new(5, ", "contiguous prefix"),
    ('37, include_str!("conversation_publication_parts_migration.sql")', '37, "SELECT 37;"', "not directly registered"),
])
def test_server_rejects_changed_legacy_inline_sql_hooks_and_registration(server_trees, before, after, error):
    old, new, _, source_rows = server_trees
    store = new / gate.SERVER_STORE
    store.write_text(store.read_text(encoding="utf-8").replace(before, after), encoding="utf-8")
    with pytest.raises(ValueError, match=error):
        gate.server_migration_proof(source_rows, old, new)


def test_server_rejects_old_unbound_copy_and_same_length_sql_replacement(server_trees):
    old, new, legacy_file, source_rows = server_trees
    with pytest.raises(ValueError, match="store.rs is not the W23T03 sealed source"):
        gate.server_migration_proof({**source_rows, gate.SERVER_STORE: gate.file_row(new, gate.SERVER_STORE)}, old, new)
    (old / legacy_file).write_bytes(b"SELECT 201;\n")
    with pytest.raises(ValueError, match="retained server SQL"):
        gate.server_migration_proof(source_rows, old, new)
    (old / legacy_file).write_bytes(b"SELECT 200;\n")
    (new / legacy_file).write_bytes(b"SELECT 201;\n")
    with pytest.raises(ValueError, match="V1-V36 included SQL"):
        gate.server_migration_proof(source_rows, old, new)
    (new / legacy_file).write_bytes(b"SELECT 200;\n")
    (new / gate.SERVER_SQL).write_bytes(b"CREATE TABLE publication_parts (id bigtext PRIMARY KEY);\n")
    with pytest.raises(ValueError, match="server V37 SQL bytes changed"):
        gate.server_migration_proof(source_rows, old, new)


def test_review_requires_exact_support_and_same_count_is_not_exact_coverage(monkeypatch):
    keys = ["leaf:test/a", gate.SERVER_ITEM, gate.PG_ITEM, "source:s0001"]
    support = "c" * 64
    monkeypatch.setattr(gate, "REVIEWED_TARGET_SUPPORT", support)
    monkeypatch.setattr(gate, "REVIEWED_CLOSURE_SHA256", gate._digest(keys))
    monkeypatch.setattr(gate, "REVIEWED_CLOSURE_COUNTS", {"leaf": 1, "postgres": 2, "source": 1})
    generated = gate.make_review(support, keys, {"witness": "source only"})
    assert generated["source_build_id"] == gate.SOURCE_BUILD
    assert [entry["item"] for entry in generated["evidence"]] == keys
    assert len({entry["evidence_sha256"] for entry in generated["evidence"]}) == len(keys)
    with pytest.raises(ValueError, match="independently reviewed pin"):
        gate.make_review("d" * 64, keys, {})
    with pytest.raises(ValueError, match="independently reviewed closure"):
        gate.make_review(support, ["leaf:test/b", *keys[1:]], {})


def test_only_the_known_empty_file_may_be_populated(tmp_path):
    output = tmp_path / "review.json"
    output.write_text(json.dumps(gate.review_header()), encoding="utf-8")
    document = {**gate.review_header(), "target_support_sha256": "c" * 64,
                "evidence": [{"item": gate.PG_ITEM, "evidence_sha256": "a" * 64}]}
    gate.save_review(output, document)
    assert json.loads(output.read_bytes()) == document
    gate.save_review(output, document)
    with pytest.raises(ValueError, match="will not overwrite"):
        gate.save_review(output, {**document, "target_support_sha256": "d" * 64})
    assert json.loads(output.read_bytes()) == document


def fixture_manifest():
    return {
        "schema_version": 2, "version": "0.2.4", "product": "\u6613\u8fb0",
        "platform": "windows-x86_64", "executable": "yichen.exe", "data_directory": "data",
        "distribution": "portable-release", "release_channel": "internal", "release_role": "update",
        "package_profile": "internal", "temporary_auth_bypass_capable": False,
        "build_id": "ab" * 32, "source_revision": "fixture",
        "activation": {
            "schema_version": 1, "startup_protocol": 2, "maintenance_policy": "program_only_no_migration",
            "selection": "whole_release", "validated_from_build_ids": [gate.SOURCE_BUILD],
        },
    }


@pytest.mark.parametrize("field,value", [
    ("release_role", "baseline"), ("version", "0.2.4-rc1"), ("temporary_auth_bypass_capable", True),
])
def test_sealed_target_must_be_exact_normal_auth_update(field, value):
    target = {**fixture_manifest(), field: value}
    with pytest.raises(ValueError, match="normal-auth internal Windows update"):
        gate.check_manifest(target, gate.TARGET_VERSION, archived=False)


def test_wrong_predecessor_is_not_a_setup_candidate():
    target = fixture_manifest()
    target["activation"]["validated_from_build_ids"].append("a" * 64)
    with pytest.raises(ValueError, match="inexact predecessor"):
        gate.check_manifest(target, gate.TARGET_VERSION, archived=False)


def test_sealed_metadata_binds_snapshot_review_and_helper_bytes(tmp_path, monkeypatch):
    root = tmp_path / "tree"
    candidate = tmp_path / "candidate"
    root.mkdir()
    candidate.mkdir()
    monkeypatch.setattr(gate, "ROOT", root)
    support = {gate.CATALOG: {"source_bindings": []}}
    review = {**gate.review_header(), "target_support_sha256": gate._digest(support)}
    legacy = gate.SERVER_DIR + "legacy_migration.sql"
    migration = {"server": {"legacy_included_sql": [{"path": legacy}]}}
    relevant = {gate.REVIEW, *gate.SUPPORT_INPUTS.values(), *gate.LEGACY_SQL, *gate.REVIEWED_MIGRATION_INPUTS,
                gate.SERVER_STORE, gate.SERVER_SQL, legacy}
    for name in relevant:
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(review) if name == gate.REVIEW else "fixture", encoding="utf-8")
    snapshot = {
        "schema_version": 1, "scope": "first_party_build_sources_and_locks", "source_revision": "fixture",
        "files": [gate.file_row(root, name) for name in sorted(relevant)],
    }
    snapshot["inputs_sha256"] = snapshot_digest(snapshot)
    (candidate / gate.SNAPSHOT).write_text(json.dumps(snapshot), encoding="utf-8")
    helper = candidate / gate.HELPER
    helper.parent.mkdir(parents=True)
    helper.write_bytes(b"inert test helper")
    target = {**fixture_manifest(), "maintenance": support, "program_files": [
        gate.file_row(candidate, gate.SNAPSHOT), gate.file_row(candidate, gate.HELPER),
        {"path": gate.MODEL_CATALOG, "sha256": "a" * 64, "size_bytes": 1},
    ]}
    manifest_path = candidate / "yichen-release-manifest.json"
    manifest_path.write_text(json.dumps(target), encoding="utf-8")
    assert gate.verify_seal(manifest_path, root, support, review, migration)["target_build_id"] == target["build_id"]
    helper.write_bytes(b"inert TEST helper")
    with pytest.raises(ValueError, match="helper bytes"):
        gate.verify_seal(manifest_path, root, support, review, migration)
    helper.write_bytes(b"inert test helper")
    (root / gate.SERVER_SQL).write_text("inactive fixture", encoding="utf-8")
    with pytest.raises(ValueError, match="sealed source snapshot does not bind"):
        gate.verify_seal(manifest_path, root, support, review, migration)
    (root / gate.SERVER_SQL).write_text("fixture", encoding="utf-8")
    (root / gate.REVIEW).write_text(json.dumps({**review, "evidence": ["wrong"]}), encoding="utf-8")
    with pytest.raises(ValueError, match="sealed source snapshot does not bind"):
        gate.verify_seal(manifest_path, root, support, review, migration)
