import json
import errno
import hashlib
import os
import sqlite3
from contextlib import closing
from copy import deepcopy
from pathlib import Path, PureWindowsPath
from types import SimpleNamespace
from urllib.parse import parse_qs, urlsplit

import pytest

from core.beichen_hub.maintenance_inspect import _inside, _readonly_meme_uri, inspect_data, main
from core.beichen_hub.xingshi_graph.design_store import (
    WORKSPACE_LAYOUT_VERSION, XingshiDesignWorkspace, _prior_formal_native_roots,
)
from core.beichen_hub.xingshi_graph.design_models import YanxianGraphStatus, YanxianPublishedGraph, xsy_canonical_hash


def _material(tmp_path: Path) -> tuple[Path, Path]:
    data = tmp_path / "data"
    (data / "identities").mkdir(parents=True)
    (data / "identities" / "catalog.json").write_text(
        json.dumps({"identities": [{"person_id": "test_person"}]}), encoding="utf-8"
    )
    design = data / "sidecars" / "beichen" / "test_person" / "runtime_state" / "beichen_hub" / "xingshi_design_workspace.json"
    workspace = XingshiDesignWorkspace(design)
    workspace.start()
    workspace.stop()
    return data, design


def test_default_design_inspection_is_inert(tmp_path: Path) -> None:
    data, design = _material(tmp_path)
    ordinary = data / "ordinary-settings.json"
    ordinary.write_bytes(b'{"user_setting":42}')
    before = _tree_state(data)
    report = inspect_data(data)
    assert report["supported"] is True
    assert report["read_only"] is True
    assert report["design_owners_checked"] == 1
    assert report["custom_sql_schema_matching_required"] is False
    assert design.is_file()
    assert _tree_state(data) == before


def test_local_021_to_022_metadata_mode_does_not_start_owners(tmp_path: Path, monkeypatch) -> None:
    import builtins
    data, _ = _material(tmp_path)
    owner = data / "sidecars" / "llm-workbench" / "test_person"
    files = {
        "conversation_framework/directory.json": {"version": 1, "generation": 0},
        "conversation_framework/schedules.json": {
            "version": 1, "generation": 0, "schedules": {}, "operations": {}, "occurrences": {},
        },
        "conversation_plugins/catalog.json": {"version": 1},
        "conversation_framework/interactive-compaction.v1.json": {"retain_percent": 25, "revision": 1},
    }
    for relative, value in files.items():
        path = owner / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(value), encoding="utf-8")
    before = _tree_state(data)
    original_import = builtins.__import__

    def beichen_only_import(name, *args, **kwargs):
        if name.startswith(("core.conversation_framework", "core.yichen_llm_workbench")):
            raise ImportError("excluded from Beichen frozen bundle")
        return original_import(name, *args, **kwargs)

    monkeypatch.setattr(builtins, "__import__", beichen_only_import)
    report = inspect_data(data, local_021_to_022=True)
    assert report["supported"] is True
    assert report["local_021_to_022"] == {
        "schema_version": 1, "scope": "registered_owner_metadata_envelopes_only",
        "authenticated_owner_readback_performed": False,
        "checked_files": {"directory": 1, "schedules": 1, "plugin_catalog": 1, "compaction": 1},
    }
    assert _tree_state(data) == before


@pytest.mark.parametrize("relative", ["conversation_framework/directory.json",
    "conversation_framework/schedules.json", "conversation_plugins/catalog.json",
    "conversation_framework/interactive-compaction.v1.json"])
def test_local_021_to_022_unknown_metadata_is_not_reset_or_reported_verbatim(tmp_path, capsys, relative):
    data, _ = _material(tmp_path)
    path = data / "sidecars/llm-workbench/test_person" / relative
    path.parent.mkdir(parents=True)
    path.write_text('{"version":999,"private_input":"NEVER_PROJECT_SYNTHETIC_MARKER"}', encoding="utf-8")
    before = _tree_state(data)
    assert main([str(data), "--local-021-to-022"]) == 2
    output = capsys.readouterr().out
    assert "NEVER_PROJECT_SYNTHETIC_MARKER" not in output
    report = json.loads(output)
    assert report["block_reasons"] == ["maintenance.local_021_to_022_owner_metadata_unreadable"]
    assert report["supported"] is False and _tree_state(data) == before


@pytest.mark.parametrize("raw", [b'{"version":1,"version":1}', b'{"version":1,"generation":false}',
                                 b'{"version":1,"projects":[]}', b'{"version":1,"generation":NaN}'])
def test_local_021_to_022_ambiguous_metadata_envelope_blocks_without_mutation(tmp_path, raw):
    data, _ = _material(tmp_path)
    path = data / "sidecars/llm-workbench/test_person/conversation_framework/directory.json"
    path.parent.mkdir(parents=True)
    path.write_bytes(raw)
    before = _tree_state(data)
    with pytest.raises(ValueError, match="^maintenance.local_021_to_022_owner_metadata_unreadable$"):
        inspect_data(data, local_021_to_022=True)
    assert _tree_state(data) == before


@pytest.mark.parametrize("first_launch", [False, True], ids=["installer-only", "startup-without-registration"])
def test_uninitialized_identity_data_is_supported_without_creating_a_catalog(tmp_path: Path, first_launch: bool) -> None:
    data = tmp_path / "data"
    for name, content in {
        "ordinary/identities/catalog.json": b"Unrelated file; never interpreted as an identity.",
        "workspaces/my-project/notes.txt": b"arbitrary user data",
        "settings.json": b'{"custom":true}',
    }.items():
        path = data / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    if first_launch:
        for name in ("identities", "postgres", "servers", "sidecars/llm-workbench", "sidecars/beichen/page-captures"):
            (data / name).mkdir(parents=True)
        (data / "identities/catalog.json.mutation.lock").touch()
    before = _tree_state(data)

    assert inspect_data(data) == {
        "schema_version": 1, "read_only": True, "supported": True, "block_reasons": [],
        "supported_design_layout": WORKSPACE_LAYOUT_VERSION, "design_owners_checked": 0,
        "design_results": [], "database_validation": "authenticated_owner_startup",
        "custom_sql_schema_matching_required": False,
    }
    assert not (data / "identities/catalog.json").exists()
    assert _tree_state(data) == before


@pytest.mark.parametrize("material", [
    "identities/catalog.json.previous",
    "identities/catalog.json.123.tmp",
    "identities/.formal-0123456789abcdef01234567.pending.yid",
    f"identities/{'a' * 64}/profile.json",
    f"workspaces/{'b' * 32}/material.txt",
    f"sidecars/beichen/{'c' * 64}/runtime_state/design.json",
    f"sidecars/beichen-control/{'d' * 64}/evidence.json",
    f"sidecars/llm-workbench/{'e' * 64}/v2_control/settings.json",
    "postgres/cluster/PG_VERSION",
    "servers/primary/server-runtime.json",
])
def test_missing_catalog_does_not_hide_owner_material(tmp_path: Path, material: str) -> None:
    data = tmp_path / "data"
    path = data / material
    path.parent.mkdir(parents=True)
    path.write_bytes(b"not opened or adopted by maintenance")
    before = _tree_state(data)

    with pytest.raises(ValueError, match="^maintenance.identity_catalog_missing$"):
        inspect_data(data)

    assert _tree_state(data) == before


@pytest.mark.parametrize("payload", [b"{", b"\xff", b"[]", b"{}", b'{"identities":"invalid"}'])
def test_bad_catalog_is_not_treated_as_uninitialized(tmp_path: Path, payload: bytes) -> None:
    data = tmp_path / "data"
    catalog = data / "identities/catalog.json"
    catalog.parent.mkdir(parents=True)
    catalog.write_bytes(payload)
    before = _tree_state(data)
    with pytest.raises(ValueError, match="^maintenance.identity_catalog_invalid$"):
        inspect_data(data)
    assert _tree_state(data) == before


@pytest.mark.parametrize("file_name", ["identities", "sidecars/beichen", "identities/catalog.json.mutation.lock"])
def test_corrupt_owned_path_is_not_an_uninitialized_identity_root(tmp_path: Path, file_name: str) -> None:
    data = tmp_path / "data"
    path = data / file_name
    path.parent.mkdir(parents=True)
    path.write_bytes(b"wrong type or nonempty lock")
    before = _tree_state(data)
    with pytest.raises(ValueError, match="^maintenance.identity_catalog_invalid$"):
        inspect_data(data)
    assert _tree_state(data) == before


def test_dangling_reparse_metadata_is_not_treated_as_a_missing_identity_root(tmp_path: Path, monkeypatch) -> None:
    data = tmp_path / "data"
    data.mkdir()
    identity_root = data / "identities"
    original_lstat = Path.lstat

    def stubbed_lstat(path):
        if path == identity_root:
            return SimpleNamespace(st_file_attributes=0x400, st_mode=0)
        return original_lstat(path)

    monkeypatch.setattr(Path, "lstat", stubbed_lstat)
    with pytest.raises(ValueError, match="^maintenance.path_link_not_supported$"):
        inspect_data(data)


def test_inaccessible_catalog_is_distinct_from_missing_catalog(tmp_path: Path, monkeypatch, capsys) -> None:
    data = tmp_path / "data"
    catalog = data / "identities/catalog.json"
    catalog.parent.mkdir(parents=True)
    original_lstat = Path.lstat

    def denied_lstat(path):
        if path == catalog:
            raise PermissionError("absolute path omitted from the final report")
        return original_lstat(path)

    monkeypatch.setattr(Path, "lstat", denied_lstat)
    assert main([str(data)]) == 2
    report = json.loads(capsys.readouterr().out)
    assert report["supported"] is False
    assert report["block_reasons"] == ["maintenance.metadata_unreadable"]
    assert report["error_type"] == "PermissionError"


def test_deferred_empty_memes_still_require_a_real_identity_catalog(tmp_path: Path) -> None:
    data = tmp_path / "data"
    data.mkdir()
    assert inspect_data(data)["supported"] is True
    with pytest.raises(ValueError, match="^maintenance.identity_catalog_missing$"):
        inspect_data(data, deferred_empty_memes=True)
    assert list(data.iterdir()) == []


def test_unpreserved_custom_draft_blocks_without_reconcile(tmp_path: Path) -> None:
    data, design = _material(tmp_path)
    state = json.loads(design.read_text(encoding="utf-8"))
    state["drafts"][0]["title"] = "user_custom_chain"
    design.write_text(json.dumps(state), encoding="utf-8")
    before = design.read_bytes()
    report = inspect_data(data)
    assert report["supported"] is False
    assert "xingshi.upgrade.unpreserved_draft" in report["block_reasons"]
    assert design.read_bytes() == before


def test_unknown_layout_is_not_silently_reset(tmp_path: Path) -> None:
    data, design = _material(tmp_path)
    state = json.loads(design.read_text(encoding="utf-8"))
    state["workspace_layout_version"] = 999
    design.write_text(json.dumps(state), encoding="utf-8")
    before = design.read_bytes()
    assert inspect_data(data)["supported"] is False
    assert design.read_bytes() == before


def test_catalog_cannot_address_outside_data(tmp_path: Path) -> None:
    data, _ = _material(tmp_path)
    (data / "identities" / "catalog.json").write_text(
        json.dumps({"identities": [{"person_id": "../outside"}]}), encoding="utf-8"
    )
    with pytest.raises(ValueError, match="identity_catalog_invalid"):
        inspect_data(data)


def test_copied_catalog_outside_package_declaration_blocks_without_reading_it(tmp_path: Path) -> None:
    data, design = _material(tmp_path)
    outside = tmp_path / "never_read_original" / "formal.yid"
    (data / "identities" / "catalog.json").write_text(json.dumps({"identities": [
        {"person_id": "test_person", "package_path": str(outside)}
    ]}), encoding="utf-8")
    before = design.read_bytes()
    report = inspect_data(data)
    assert report["supported"] is False
    assert "maintenance.identity_catalog_requires_relocation" in report["block_reasons"]
    assert not outside.exists()
    assert design.read_bytes() == before


def _prior_builtin_inventory(design: Path, root_index: int = 0) -> dict:
    state = json.loads(design.read_text(encoding="utf-8"))
    root = _prior_formal_native_roots()[root_index]
    inventory = set(root.draft_snapshot.view_groups[0].included_tables)
    state["tables"] = [
        table for table in state["tables"] if table["table_name"] in inventory
    ]
    state["published_graphs"] = [root.model_dump(mode="json")]
    state["drafts"] = [root.draft_snapshot.model_copy(
        update={"status": YanxianGraphStatus.DRAFT},
    ).model_dump(mode="json")]
    return state


@pytest.mark.parametrize("root_index", [0, 1, 2, 3])
def test_known_prior_builtin_inventory_is_a_read_only_default_refresh(tmp_path: Path, root_index: int) -> None:
    data, design = _material(tmp_path)
    previous = _prior_builtin_inventory(design, root_index)
    design.write_text(json.dumps(previous), encoding="utf-8")
    before = design.read_bytes()
    report = inspect_data(data)
    assert report["supported"] is True
    owner = report["design_results"][0]
    assert owner["default_projection_refresh"] is True
    assert owner["default_projection_refresh_reason"] == "formal_v4_autonomous_task_and_native_projection"
    assert owner["previous_builtin_graph_hash"] == previous["published_graphs"][0]["graph_hash"]
    assert design.read_bytes() == before


@pytest.mark.parametrize("root_index", [0, 3])
@pytest.mark.parametrize("change", ["title", "node", "edge", "unknown_table", "extra_draft", "governed_root", "multiple_roots", "native_metadata", "extra_node", "forged_hash"])
def test_prior_builtin_fields_do_not_hide_custom_material(tmp_path: Path, change: str, root_index: int) -> None:
    data, design = _material(tmp_path)
    state = _prior_builtin_inventory(design, root_index)
    graph = state["published_graphs"][0]
    if change == "unknown_table":
        table = deepcopy(state["tables"][0])
        table["table_name"] = "user_custom_table"
        state["tables"].append(table)
    elif change == "extra_draft":
        state["drafts"].append(deepcopy(state["drafts"][0]))
    elif change == "governed_root":
        graph.update({
            "governance_proposal_id": "test_prior_governed_chain",
            "governance_candidate_sha256": "e" * 64,
            "governance_base_graph_hash": "f" * 64,
            "governance_revision": 1,
        })
    elif change == "multiple_roots":
        state["published_graphs"].append(_prior_formal_native_roots()[1].model_dump(mode="json"))
    elif change == "native_metadata":
        graph["enabled"] = False
    elif change == "forged_hash":
        graph["draft_snapshot"]["nodes"][0]["description"] = "Unapproved changed definition with the old claimed hash."
    else:
        for draft in (state["drafts"][0], graph["draft_snapshot"]):
            if change == "title":
                draft["title"] = "user_custom_title"
            elif change == "node":
                draft["nodes"][0]["prompt_template"] = "user_custom_prompt"
            elif change == "extra_node":
                node = deepcopy(draft["nodes"][0])
                node["node_id"] = "user_custom_node"
                draft["nodes"].append(node)
            else:
                draft["edges"][0]["label"] = "user_custom_edge"
        if change == "title":
            graph["title"] = "user_custom_title"
        graph["graph_hash"] = xsy_canonical_hash(graph["draft_snapshot"])
    design.write_text(json.dumps(state), encoding="utf-8")
    before = design.read_bytes()
    report = inspect_data(data)
    assert report["supported"] is False
    assert design.read_bytes() == before


def _meme_material(tmp_path: Path, fixture: str = "empty") -> tuple[Path, Path]:
    data = tmp_path / "data"
    (data / "identities").mkdir(parents=True)
    (data / "identities/catalog.json").write_text(json.dumps({"identities": [
        {"person_id": "test_person"}, {"person_id": "missing_person"},
    ]}), encoding="utf-8")
    database = data / "sidecars/beichen/test_person/meme_library/catalog.sqlite3"
    database.parent.mkdir(parents=True)
    source = Path(__file__).resolve().parents[2] / "apps/yichen-maintenance/tests/fixtures/memes" / (fixture + ".sqlite3")
    database.write_bytes(source.read_bytes())
    return data, database


def _tree_state(root: Path) -> tuple[list[tuple[str, int]], dict]:
    paths = list(root.rglob("*"))
    return (sorted([(path.relative_to(root).as_posix(), path.stat().st_mtime_ns) for path in paths]
                   + [(".", root.stat().st_mtime_ns)]),
            {path.relative_to(root).as_posix(): (path.read_bytes(), path.stat().st_mtime_ns)
             for path in paths if path.is_file()})


def test_deferred_empty_meme_inspection_checks_all_identities_without_design_or_data_writes(tmp_path: Path) -> None:
    data, database = _meme_material(tmp_path)
    before = _tree_state(data)
    report = inspect_data(data, deferred_empty_memes=True)
    assert report["supported"] is True and report["read_only"] is True
    assert report["design_owners_checked"] == 0
    evidence = report["deferred_empty_meme_initialization"]
    assert evidence["scope"] == "a07_empty_meme_catalog_schema_0_to_1"
    assert evidence["source_schema_version"] == 0 and evidence["target_schema_version"] == 1
    libraries = {entry["person_id"]: entry for entry in evidence["libraries"]}
    assert libraries["missing_person"]["status"] == "absent"
    old = libraries["test_person"]
    assert old["path"] == database.relative_to(data).as_posix()
    assert old["sha256"] == hashlib.sha256(database.read_bytes()).hexdigest()
    assert old["item_count"] == old["item_tag_count"] == 0
    catalog_bytes = (data / "identities/catalog.json").read_bytes()
    assert evidence["identity_catalog"]["sha256"] == hashlib.sha256(catalog_bytes).hexdigest()
    assert _tree_state(data) == before


@pytest.mark.parametrize("fixture,reason", [
    ("nonempty", "maintenance.meme_legacy_library_not_empty"),
    ("orphan-tags", "maintenance.meme_legacy_library_not_empty"),
    ("future", "maintenance.meme_legacy_schema_required"),
    ("lookalike", "maintenance.meme_legacy_schema_invalid"),
])
def test_deferred_meme_inspection_rejects_nonempty_unknown_and_sqlite_prefix_lookalikes_without_writes(tmp_path: Path, fixture: str, reason: str) -> None:
    data, _ = _meme_material(tmp_path, fixture)
    before = _tree_state(data)
    report = inspect_data(data, deferred_empty_memes=True)
    assert report["supported"] is False
    assert reason in report["block_reasons"]
    assert _tree_state(data) == before


def test_deferred_meme_inspection_counts_trashed_images_as_nonempty(tmp_path: Path) -> None:
    data, database = _meme_material(tmp_path, "nonempty")
    with closing(sqlite3.connect(database)) as connection, connection:
        connection.execute("UPDATE items SET deleted=1")
    before = _tree_state(data)
    assert "maintenance.meme_legacy_library_not_empty" in inspect_data(data, deferred_empty_memes=True)["block_reasons"]
    assert _tree_state(data) == before


@pytest.mark.parametrize("suffix", ["-wal", "-shm", "-journal"])
def test_deferred_meme_inspection_rejects_even_empty_sqlite_companions_without_opening_them(tmp_path: Path, suffix: str) -> None:
    data, database = _meme_material(tmp_path)
    database.with_name(database.name + suffix).write_bytes(b"")
    before = _tree_state(data)
    assert "maintenance.meme_sqlite_recovery_required" in inspect_data(data, deferred_empty_memes=True)["block_reasons"]
    assert _tree_state(data) == before


def test_deferred_meme_inspection_never_ignores_committed_wal_or_creates_a_new_shm(tmp_path: Path) -> None:
    data, database = _meme_material(tmp_path)
    with closing(sqlite3.connect(database)) as connection, connection:
        assert connection.execute("PRAGMA journal_mode=WAL").fetchone()[0] == "wal"
        connection.execute("INSERT INTO items(id,name,category_id,original_hash,original_metadata) VALUES('m_wal','synthetic','c_test','synthetic','{}')")
        connection.commit()
        assert database.with_name(database.name + "-wal").stat().st_size > 0
        before = _tree_state(data)
        assert "maintenance.meme_sqlite_recovery_required" in inspect_data(data, deferred_empty_memes=True)["block_reasons"]
        assert _tree_state(data) == before


def test_deferred_meme_inspection_refuses_hardlink_aliases(tmp_path: Path) -> None:
    data, database = _meme_material(tmp_path)
    alias = tmp_path / "owned-hardlink.sqlite3"
    try:
        alias.hardlink_to(database)
    except OSError as error:
        if isinstance(error, PermissionError) or getattr(error, "winerror", None) in {50, 1314} or error.errno in {errno.ENOTSUP, errno.EOPNOTSUPP}:
            pytest.skip(f"Real hardlink creation unavailable in this permission boundary: {type(error).__name__}; real alias rejection not verified")
        raise
    before = _tree_state(data)
    assert "maintenance.path_alias_not_supported" in inspect_data(data, deferred_empty_memes=True)["block_reasons"]
    assert _tree_state(data) == before


def test_deferred_meme_inspection_refuses_unknown_owners(tmp_path: Path) -> None:
    data, database = _meme_material(tmp_path)
    unknown = data / "sidecars/beichen/unregistered/meme_library/catalog.sqlite3"
    unknown.parent.mkdir(parents=True)
    unknown.write_bytes(database.read_bytes())
    before = _tree_state(data)
    assert "maintenance.meme_unknown_owner_library" in inspect_data(data, deferred_empty_memes=True)["block_reasons"]
    assert _tree_state(data) == before


def test_inside_rejects_stubbed_alias_metadata_without_claiming_a_real_hardlink(tmp_path: Path, monkeypatch) -> None:
    data, database = _meme_material(tmp_path)
    original_stat = Path.stat

    def aliased_stat(path, *arguments, **keywords):
        result = original_stat(path, *arguments, **keywords)
        if path == database:
            return SimpleNamespace(st_mode=result.st_mode, st_nlink=2)
        return result

    monkeypatch.setattr(Path, "stat", aliased_stat)
    with pytest.raises(ValueError, match="maintenance.path_alias_not_supported"):
        _inside(data, database)


def test_deferred_meme_inspection_does_not_adopt_unrelated_document_directories(tmp_path: Path) -> None:
    data, _ = _meme_material(tmp_path)
    document = data / "documents/meme_library/user.txt"
    document.parent.mkdir(parents=True)
    document.write_bytes(b"unrelated personal document")
    before = _tree_state(data)
    assert inspect_data(data, deferred_empty_memes=True)["supported"] is True
    assert _tree_state(data) == before


def test_deferred_meme_inspection_refuses_a_default_name_command_conflict_without_changing_profile(tmp_path: Path) -> None:
    data, database = _meme_material(tmp_path)
    with closing(sqlite3.connect(database)) as connection, connection:
        profile = json.loads(connection.execute("SELECT profile FROM meta WHERE singleton=1").fetchone()[0])
        profile["separator"] = "默"
        connection.execute("UPDATE meta SET profile=? WHERE singleton=1", (json.dumps(profile),))
    before = _tree_state(data)
    assert "maintenance.meme_command_profile_conflict" in inspect_data(data, deferred_empty_memes=True)["block_reasons"]
    assert _tree_state(data) == before


def test_same_contract_inspection_does_not_require_an_unversioned_meme_library(tmp_path: Path) -> None:
    data, _ = _meme_material(tmp_path, "future")
    before = _tree_state(data)
    report = inspect_data(data)
    assert report["supported"] is True
    assert "deferred_empty_meme_initialization" not in report


def test_a07_prior_native_root_matches_the_independent_approved_artifact_fixture() -> None:
    fixture = json.loads((Path(__file__).parent / "fixtures/xingshi-native-010-a07.json").read_text(encoding="utf-8"))
    assert fixture["provenance"]["build_id"] == "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730"
    assert fixture["provenance"]["manifest_sha256"] == "12fba956c40534cbd0499a8e787952cb6f9b3e7cff74d9062e721b656fe86737"
    assert fixture["provenance"]["program_sha256"] == "303bbafe75ce9e81bd24c7f35e43aae6764434c66e88354429faf80ff90f3661"
    assert fixture["provenance"]["modules"] == {
        "core.beichen_hub.xingshi_graph.design_store": "a46ebbdfdbecc2a693dc0fde6cb42019b0d9c11a099fd3db36d8531d38409c3a",
        "core.beichen_hub.xingshi_graph.formal_task_guidance": "994fe89339d497ba071b0b9ac4733d6b36063997f00af069c5583e33bb21bd54",
    }
    expected = YanxianPublishedGraph.model_validate(fixture["native_root"])
    assert expected.graph_hash == "4711f53880ba52f766c54a694dcac1b46879e9be367e10647abfbfcfa4d48d12"
    assert xsy_canonical_hash(expected.draft_snapshot.model_dump(mode="json")) == expected.graph_hash
    actual = next(root for root in _prior_formal_native_roots() if root.graph_hash == expected.graph_hash)
    assert actual == expected


def test_a07_bridge_does_not_accept_future_generator_drift() -> None:
    from core.beichen_hub.xingshi_graph.design_store import _current_formal_draft

    draft = _current_formal_draft()
    changed = draft.nodes[0].model_copy(update={"description": "Unreviewed future generator change."})
    future = draft.model_copy(update={"nodes": [changed, *draft.nodes[1:]]})
    assert all(root.graph_hash != "4711f53880ba52f766c54a694dcac1b46879e9be367e10647abfbfcfa4d48d12"
               for root in _prior_formal_native_roots(future))


@pytest.mark.parametrize("verbatim", [False, True], ids=["local_drive", "local_verbatim_drive"])
def test_readonly_meme_uri_uses_local_drive_uri_not_an_authority(verbatim: bool) -> None:
    plain = PureWindowsPath("I:/local space #%\u6d4b\u8bd5/catalog.sqlite3")
    path = PureWindowsPath("\\\\?\\" + str(plain)) if verbatim else plain
    uri = _readonly_meme_uri(path)
    parsed = urlsplit(uri)
    assert parsed.scheme == "file" and parsed.netloc == ""
    assert uri.split("?", 1)[0] == plain.as_uri()
    assert parse_qs(parsed.query) == {"mode": ["ro"], "immutable": ["1"]}


@pytest.mark.parametrize("path", [
    PureWindowsPath("\\\\server\\share\\catalog.sqlite3"),
    PureWindowsPath("\\\\?\\UNC\\server\\share\\catalog.sqlite3"),
    PureWindowsPath("\\\\.\\I:\\catalog.sqlite3"),
    PureWindowsPath("\\\\?\\Volume{00000000-0000-0000-0000-000000000000}\\catalog.sqlite3"),
    PureWindowsPath("I:relative.sqlite3"),
], ids=["unc", "verbatim_unc", "device", "volume_device", "drive_relative"])
def test_readonly_meme_uri_does_not_expand_namespace_authority(path: PureWindowsPath) -> None:
    with pytest.raises(ValueError, match=r"^maintenance.meme_catalog_path_invalid$"):
        _readonly_meme_uri(path)


@pytest.mark.skipif(os.name != "nt", reason="actual Windows canonical drive-path contract")
def test_windows_verbatim_inspection_preserves_empty_catalog_and_source_proven_a07_graph(tmp_path: Path) -> None:
    local = tmp_path / "local data #%\u6d4b\u8bd5"
    local.mkdir()
    data, database = _meme_material(local)
    design = data / "sidecars/beichen/test_person/runtime_state/beichen_hub/xingshi_design_workspace.json"
    workspace = XingshiDesignWorkspace(design)
    workspace.start()
    workspace.stop()
    state = _prior_builtin_inventory(design, 3)
    design.write_text(json.dumps(state), encoding="utf-8")
    before = _tree_state(data)
    report = inspect_data(Path("\\\\?\\" + str(data.resolve())), deferred_empty_memes=True)
    assert report["supported"] is True and report["block_reasons"] == []
    assert report["design_results"][0]["previous_builtin_graph_hash"] == "4711f53880ba52f766c54a694dcac1b46879e9be367e10647abfbfcfa4d48d12"
    assert report["deferred_empty_meme_initialization"]["supported"] is True
    assert _tree_state(data) == before
    # The corrected URI remains enforced read-only, not a raw filename fallback.
    with closing(sqlite3.connect(_readonly_meme_uri(Path("\\\\?\\" + str(database.resolve()))), uri=True)) as db:
        with pytest.raises(sqlite3.OperationalError, match="readonly"):
            db.execute("DELETE FROM meta")
    assert _tree_state(data) == before
    assert _tree_state(data) == before
