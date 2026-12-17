from __future__ import annotations

from contextlib import closing, contextmanager
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
from types import SimpleNamespace

import pytest

from core.conversation_framework import FrameworkError, design_documents as design
from core.conversation_framework.native_host import NativeConversationHost
from tests.fixtures import rel022_conversation_sources as witness
from tests.yichen_llm_workbench.test_conversation_framework import MODEL, start
from tools.architecture import check_release_schema_matrix as checker
from tools.release import generate_local_024_upgrade_review as review
from tools.release.a13_upgrade_preflight import affected_keys


PERSON = "a" * 64
IDENTITY = {**witness.IDENTITY, "owner_person_id": PERSON}
WORKBENCH_ROOT = Path("Data/sidecars/llm-workbench")
WORKBENCH = WORKBENCH_ROOT / PERSON
RELATIVE_DB = Path("conversation_framework/design_documents/documents-v1.sqlite3")
PAGE = {"title": "Readback page", "body": "# The original authored text\nKeep both lines."}


@pytest.fixture
def declarations():
    catalog = checker.validate_persistent_catalog(json.loads(checker.PERSISTENT_CATALOG_PATH.read_bytes()))
    leaves = {leaf["leaf_id"]: leaf for owner in catalog["owners"]
              if owner["owner"] == "yichen.conversation_framework" for leaf in owner["leaves"]}
    return catalog, leaves


def test_design_catalog_registers_exact_owner_codecs_and_directory_reader_writer(declarations):
    catalog, leaves = declarations
    checker.validate_catalog_coverage(catalog)
    leaf = leaves["design-documents"]
    assert leaf["root_binding"]["paths"] == [RELATIVE_DB.as_posix(), RELATIVE_DB.as_posix() + "-journal"]
    root = next(row for row in catalog["roots"] if row["root_id"] == leaf["root_binding"]["root_id"])
    assert root["path_template"] == "sidecars/llm-workbench/{person}" and root["backup_scope"] == "whole_data"
    assert leaf["scope_binding"] == "identity_sidecar" and leaf["preservation"] == "pending_responsibility"
    directory = leaves["directory-and-permissions"]
    assert {"s0730"} <= set(directory["reader_bindings"]) & set(directory["writer_bindings"])
    selected = {*root["construction_sources"], *leaf["root_binding"]["construction_sources"],
                *leaf["writer_bindings"], *leaf["reader_bindings"], *leaf["codec_bindings"],
                *(key for field in leaf["format_descriptor"]["fields"] for key in field["descriptor"]["source_bindings"])}
    for row in catalog["source_bindings"]:
        if row["source_id"] in selected:
            assert checker.source_snapshot(checker.ROOT / row["path"], row["selector"]) == {
                key: row[key] for key in ("sha256", "value") if key in row
            }


@pytest.mark.parametrize("changed,error", [
    ("drop-journal", "owner/leaf/root/codec footprint"),
    ("claim-wal", "owner/leaf/root/codec footprint"),
    ("claim-v2", "exact SQLite application ID and V1"),
    ("claim-other-app", "exact SQLite application ID and V1"),
])
def test_catalog_rejects_changed_design_storage_contract(declarations, changed, error):
    catalog, leaves = declarations
    leaf = leaves["design-documents"]
    if changed == "drop-journal":
        leaf["root_binding"]["paths"].pop()
    elif changed == "claim-wal":
        leaf["root_binding"]["paths"].append(RELATIVE_DB.as_posix() + "-wal")
    else:
        index, value = (1, 2) if changed == "claim-v2" else (0, 0x59434445)
        leaf["format_descriptor"]["fields"][index]["descriptor"]["read_versions"].append(value)
    with pytest.raises(ValueError, match=error):
        checker.validate_catalog_coverage(checker.validate_persistent_catalog(catalog))


def unexpected_gateway(**request):
    raise AssertionError(f"source witness must not reach a gateway: {request['operation']}")


@contextmanager
def opened(fixture, *, identity=IDENTITY):
    data = fixture / WORKBENCH_ROOT / identity["owner_person_id"]
    resources = fixture / "resource-data"
    resources.mkdir(parents=True, exist_ok=True)
    host = NativeConversationHost(roots=SimpleNamespace(data_root=data, resource_root=resources),
                                  model_options=lambda: (MODEL,), tool_options=lambda: tuple(design.DESIGN_REFS),
                                  gateway=SimpleNamespace(request=unexpected_gateway), enable_plugin_mcp=False)

    def invocation(operation, payload):
        return host.invocation({**identity, "operation": operation, "payload": payload})

    def call(operation, payload=None):
        values = {} if payload is None else payload
        with invocation(operation, values):
            return host.read_events(**values, after_sequence=0, limit=32) if operation == witness.READ else host.dispatch(operation, values)

    try:
        yield host, call, invocation
    finally:
        host.close()


def create_file(lane, entry):
    host, _, invocation = lane
    target = witness.scope(entry["session"])
    with invocation(witness.READ, target):
        binding = host.issue_binding(**target)
        turn = start(binding)
    keys = {key: turn[key] for key in ("turn_id", "turn_epoch")}

    def execute(action, arguments, operation_id=None):
        return host._execute_design_tool(binding, action, arguments, **keys,
                                        operation_id=operation_id or witness.uid(), fresh=lambda: True)

    args = {"selection_ref": execute("inspect", {})["selection_ref"], "title": "Private outline",
            "format": "docx", "pages": [PAGE]}
    once = witness.uid()
    result = execute("create_file", args, once)
    assert execute("create_file", args, once) == result
    return result["file"]


def target(entry):
    return {**witness.scope(entry["session"]), "owner_epoch": entry["session"]["owner_epoch"]}


def test_fresh_design_is_lazy_and_cold_copy_preserves_pages_and_owner(tmp_path):
    source, restored = tmp_path / "fresh", tmp_path / "cold-copy"
    database = source / WORKBENCH / RELATIVE_DB
    with opened(source) as lane:
        _, call, _ = lane
        assert call(design.LIST) == {"entries": [], "next_cursor": None}
        entry = call(design.CREATE, {"mutation_id": witness.uid(), "title": "Private design"})["entry"]
        assert call(design.VIEW, target(entry))["file"] is None
        assert not database.parent.exists()
        expected = {**create_file(lane, entry), "pages": [PAGE]}
        assert call(design.VIEW, target(entry))["file"] == expected
    assert database.is_file() and not database.with_name(database.name + "-journal").exists()
    with closing(sqlite3.connect(database.as_uri() + "?mode=ro", uri=True)) as db:
        assert db.execute("PRAGMA application_id").fetchone() == (0x59434444,)
        assert db.execute("PRAGMA user_version").fetchone() == (1,)
        assert db.execute("SELECT COUNT(*) FROM design_receipts").fetchone() == (1,)

    shutil.copytree(source / "Data", restored / "Data")
    copy = restored / WORKBENCH / RELATIVE_DB
    assert copy.read_bytes() == database.read_bytes()
    with opened(restored) as (_, call, _):
        [result] = call(design.LIST)["entries"]
        assert target(result) == target(entry)
        assert result["active_file_id"] == expected["file_id"]
        assert call(design.VIEW, target(result))["file"] == expected
        assert call(witness.PREFIX + "session.list")["sessions"] == []
    for different in ({"workspace_id": "another-workspace"}, {"owner_person_id": "b" * 64, "subject_id": "another-person"}):
        with opened(restored, identity={**IDENTITY, **different}) as (_, call, _):
            assert call(design.LIST) == {"entries": [], "next_cursor": None}
            with pytest.raises(FrameworkError, match="session_denied"):
                call(design.VIEW, target(entry))


@pytest.mark.skipif(not review.SOURCE_MANIFEST.is_file() or not review.SOURCE_TREE.is_dir(),
                    reason="W23T03 retained source tree and program controls required")
def test_exact_predecessor_nonempty_conversations_open_without_a_design_database(tmp_path, declarations):
    old, _ = review.load_source(review.SOURCE_MANIFEST)
    catalog, _ = declarations
    review.validate_design_document_addition(old[review.CATALOG], catalog)
    affected = set(affected_keys(old[review.CATALOG], catalog))
    assert {"leaf:yichen.conversation_framework/design-documents",
            "leaf:yichen.conversation_framework/directory-and-permissions"} <= affected
    # The original test harness checks every imported predecessor module against
    # the manifest-bound source file list. It runs no installed program.
    prior = tmp_path / "w23t03-source-owner"
    prior.mkdir()
    seeded = subprocess.run([sys.executable, "-IB", witness.__file__, str(review.SOURCE_TREE),
                             str(review.SOURCE_MANIFEST), review.SOURCE_SHA256, str(prior), "history-full"],
                            cwd=prior, capture_output=True, text=True, encoding="utf-8", timeout=60)
    assert seeded.returncode == 0, seeded.stderr
    original = json.loads(seeded.stdout)
    assert original["source"]["build_id"] == review.SOURCE_BUILD
    state = tmp_path / "target-source-owner"
    workbench = state / WORKBENCH
    shutil.copytree(prior / "data", workbench)
    database, directory = workbench / RELATIVE_DB, workbench / "conversation_framework/directory.json"
    contents = directory.read_bytes()
    before = json.loads(contents)
    assert before["version"] == 1 and not database.parent.exists()
    scopes = {name: witness.scope(original[name]) for name in ("target", "neighbor")}
    history_events = {"target": original["target_history"], "neighbor": original["peer_history"]}
    history_paths = [workbench / "conversation_framework/history" / value["conversation_id"] / "events.jsonl"
                     for value in scopes.values()]
    histories = {path: path.read_bytes() for path in history_paths}
    old_create = next(item for item in before["mutations"].values()
                      if item["conversation_id"] == scopes["target"]["conversation_id"])
    assert old_create["operation"] == "session.create"
    mutation_id = old_create["response"]["mutation_id"]
    with opened(state) as lane:
        _, call, _ = lane
        assert call(design.LIST)["entries"] == [] and not database.parent.exists()
        for name, scope in scopes.items():
            assert call(witness.READ, scope)["events"] == history_events[name]
        assert directory.read_bytes() == contents
        entry = call(design.CREATE, {"mutation_id": mutation_id, "title": "New private design"})["entry"]
        expected = {**create_file(lane, entry), "pages": [PAGE]}
    after = json.loads(directory.read_bytes())
    assert after["version"] == before["version"]
    for name in ("projects", "sessions", "mutations"):
        assert {key: after[name][key] for key in before[name]} == before[name]
    [receipt] = [row for key, row in after["mutations"].items() if key not in before["mutations"]]
    assert receipt.keys() == old_create.keys() and receipt["operation"] == "session.create"
    assert receipt["response"].keys() == old_create["response"].keys()
    assert receipt["response"]["mutation_id"] == mutation_id
    with opened(state) as (_, call, _):
        assert call(design.VIEW, target(entry))["file"] == expected
        ordinary = call(witness.PREFIX + "session.list")["sessions"]
        assert sorted(witness.scope(row)["conversation_id"] for row in ordinary) == sorted(
            value["conversation_id"] for value in scopes.values())
        for name, scope in scopes.items():
            assert call(witness.READ, scope)["events"] == history_events[name]
    assert all(path.read_bytes() == raw for path, raw in histories.items())


def test_cold_copy_keeps_rollback_journal_and_recovers_committed_page(tmp_path):
    source, restored = tmp_path / "closed-interrupted", tmp_path / "retained-copy"
    with opened(source) as lane:
        _, call, _ = lane
        entry = call(design.CREATE, {"mutation_id": witness.uid(), "title": "Original committed design"})["entry"]
        expected = {**create_file(lane, entry), "pages": [PAGE]}
    database = source / WORKBENCH / RELATIVE_DB
    journal = database.with_name(database.name + "-journal")
    committed = database.read_bytes()
    # The isolated SQLite writer exits without closing or committing. Spill a
    # dirty page to disk so the rollback journal is required, not just declared.
    subprocess.run([sys.executable, "-IB", "-c", """
import os
import sqlite3
import sys
db = sqlite3.connect(sys.argv[1])
db.executescript('PRAGMA cache_size=1; PRAGMA synchronous=FULL; BEGIN IMMEDIATE;')
db.execute('UPDATE design_pages SET body=?', ('uncommitted ' * 16384,))
os._exit(0)
""", str(database)], cwd=source, check=True, timeout=30)
    assert journal.stat().st_size > 512 and database.read_bytes() != committed
    shutil.copytree(source / "Data", restored / "Data")
    retained = restored / WORKBENCH / RELATIVE_DB
    assert retained.read_bytes() == database.read_bytes()
    assert retained.with_name(journal.name).read_bytes() == journal.read_bytes()
    with opened(restored) as (_, call, _):
        assert call(design.VIEW, target(entry))["file"] == expected
    assert not retained.with_name(journal.name).exists()
    assert journal.is_file(), "readback must not repair the original interrupted fixture"
