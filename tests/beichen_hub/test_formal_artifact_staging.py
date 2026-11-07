from __future__ import annotations

import errno
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub.xingshi_graph.formal_analysis import XingshiFormalArtifactStore, _sha256_json
from core.beichen_hub.xingshi_graph.formal_artifact_lifecycle import (
    FormalArtifactLifecycle, FormalArtifactLifecycleError, _PUBLICATION_FILES_SCHEMA, _SCHEMA,
)
from core.beichen_hub.xingshi_graph.sqlite_database import SQLiteDatabase

from .test_formal_artifact_lifecycle import _metadata, _safe


def _producer_store(directory):
    store = XingshiFormalArtifactStore(directory)
    view = {"version": "xingshi.reading.v1", "source_kind": "prepared_formal_memory",
        "selected_evidence_batches": [], "allowed_source_refs": [], "available_evidence_refs": [],
        "formal_table_views": {"events": [{"event_id": "event-1", "summary": "original", "revision": 3}]},
        "formal_table_bindings": {"events": {"event-1": 3}}}
    view["view_sha256"] = _sha256_json(view)
    store.save_reading_view(view)
    metadata = {**_metadata(), "formal_reading_view_sha256": view["view_sha256"]}
    run_id = "run_" + "1" * 32
    binding = store.register_admitted_formal_task_binding(run_id, metadata)
    return store, metadata, binding


_CRASH_PRODUCER = r"""
import json,os,sqlite3,sys
from pathlib import Path
from tests.beichen_hub.test_formal_artifact_staging import _producer_store
from core.beichen_hub.xingshi_graph import formal_material_index

directory=Path(sys.argv[1]); phase=sys.argv[2]; marker=Path(sys.argv[3])
store,metadata,binding=_producer_store(directory)
initial_index=None
if phase.startswith('index_growth_'):
    initial_index=store.material_resolver(binding)

def crash():
    rows=store.artifact_lifecycle._owner.database.read_all('SELECT * FROM publication_files ORDER BY file_id')
    owned=[{**dict(row),'exists':(directory/row['relative_path']).exists()} for row in rows]
    data={'metadata':metadata,'binding':binding,'owned':owned,'phase':phase}
    with marker.open('w',encoding='utf-8') as stream:
        json.dump(data,stream); stream.flush(); os.fsync(stream.fileno())
    os._exit(17)

original_open=Path.open
def stage_open(path,*args,**kwargs):
    if phase=='index_before_stage' and path.parent.name=='reading_indexes' and path.name.endswith('.tmp'):
        crash()
    return original_open(path,*args,**kwargs)
Path.open=stage_open

original_replace=os.replace
def replace(source,target):
    source=Path(source); target=Path(target)
    if source.name.endswith('.tmp'):
        if phase=='index_before_replace' and target.parent.name=='reading_indexes': crash()
        if phase=='blob_before_replace' and target.parent.name=='blobs': crash()
        if phase=='manifest_before_replace' and target.parent.name=='manifests': crash()
        if phase=='index_after_replace' and target.parent.name=='reading_indexes':
            original_replace(source,target); crash()
    return original_replace(source,target)
os.replace=replace

original_connect=sqlite3.connect
class CrashConnection(sqlite3.Connection):
    def execute(self,sql,parameters=()):
        result=super().execute(sql,parameters)
        if sql.startswith('INSERT'):
            if phase=='index_stage_journal' or phase.startswith('index_growth_'):
                crash()
        return result
def connect(database,*args,**kwargs):
    path=Path(database)
    if phase=='index_stage_journal' and path.name.endswith('.tmp'):
        kwargs['factory']=CrashConnection
    elif phase.startswith('index_growth_') and initial_index is not None and path==initial_index.path:
        kwargs['factory']=CrashConnection
    return original_connect(database,*args,**kwargs)
sqlite3.connect=connect

if phase=='index_growth_exact':
    initial_index.save_exact_pages('source_000001',1024,[[{'text':'pending '*2000}]])
elif phase=='index_growth_reflection':
    initial_index.save_legacy_reflection(binding['beichen_run_id'],{
        'reflection_context':{'goal':'working','evidence_pages':[{'records':[{'text':'pending '*2000}]}]}})
elif phase.startswith('index_'):
    store.material_resolver(binding)
else:
    store.save_formal_tool_result(binding['beichen_run_id'],{'body':'complete result '*2000})
raise AssertionError('the actual producer did not reach its crash point')
"""


@pytest.mark.parametrize("phase", ["index_before_stage", "index_stage_journal", "index_before_replace",
    "index_after_replace", "index_growth_exact", "index_growth_reflection", "blob_before_replace",
    "manifest_before_replace"])
def test_actual_producer_hard_crash_recovers_only_registered_stage_files(phase, tmp_path):
    directory = tmp_path / "formal"
    marker = tmp_path / "crash.json"
    completed = subprocess.run([sys.executable, "-c", _CRASH_PRODUCER, str(directory), phase, str(marker)],
        cwd=Path(__file__).resolve().parents[2], capture_output=True, text=True, timeout=30)
    assert completed.returncode == 17, completed.stdout + completed.stderr
    receipt = json.loads(marker.read_text(encoding="utf-8"))
    assert receipt["owned"]
    if phase == "index_before_stage":
        assert all(not row["exists"] for row in receipt["owned"])
    if phase == "index_stage_journal":
        assert any(row["role"] == "stage_journal" and row["exists"] for row in receipt["owned"])
    if phase.startswith("index_growth_"):
        assert any(row["role"] == "final_journal" and row["exists"] for row in receipt["owned"])
    if phase in {"blob_before_replace", "manifest_before_replace", "index_before_replace"}:
        assert any(row["role"] == "stage" and row["exists"] for row in receipt["owned"])
    digest = receipt["metadata"]["formal_reading_view_sha256"]
    original = directory / "inputs" / f"{digest}.json"
    original_bytes = original.read_bytes()
    unknown_stage = directory / "reading_indexes" / f".{digest}.sqlite3.{'0' * 32}.tmp"
    unknown_stage.parent.mkdir(parents=True, exist_ok=True)
    unknown_stage.write_bytes(b"unowned stage")
    retained = []
    for name in ("source_manifests", "proposals", "outcomes", "formal_task_states", "backup"):
        path = directory / name / "retained-authority.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"authoritative recovery material")
        retained.append(path)
    reopened = XingshiFormalArtifactStore(directory)
    try:
        lifecycle = reopened.artifact_lifecycle
        binding = reopened.register_admitted_formal_task_binding(receipt["binding"]["beichen_run_id"], receipt["metadata"])
        if phase.startswith("index_growth_"):
            assert lifecycle._owner.database.read_one("SELECT state FROM artifacts WHERE artifact_key=?", (f"view:{digest}",))[0] == "staging_recovery"
            with pytest.raises(FormalArtifactLifecycleError, match="artifact_unavailable"):
                with lifecycle.pin(binding, f"view:{digest}"):
                    pass
        lifecycle.collect(_safe)
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publication_files")[0] == 0
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publications")[0] == 0
        for row in receipt["owned"]:
            assert not (directory / row["relative_path"]).exists()
            assert not (directory / row["trash_path"]).exists()
        assert original.read_bytes() == original_bytes
        assert unknown_stage.read_bytes() == b"unowned stage"
        assert all(path.read_bytes() == b"authoritative recovery material" for path in retained)
        if phase.startswith("index_"):
            index = reopened.material_resolver(binding)
            assert index.view_sha256 == digest
            assert index.row("events", "event-1")["summary"] == "original"
            assert not Path(f"{index.path}-journal").exists()
        else:
            value = {"body": "complete result " * 2000}
            locator = reopened.save_formal_tool_result(binding["beichen_run_id"], value)
            response = reopened.read_formal_tool_result(binding["beichen_run_id"], locator["result_ref"],
                byte_start=0, maximum_payload_bytes=128 * 1024)
            assert json.loads(response["chunk_text"]) == value
            assert response["next_read_request"] is None
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publication_files")[0] == 0
    finally:
        reopened.close()


def test_actual_result_writer_stage_registration_precedes_io_and_active_publication_is_not_collected(tmp_path, monkeypatch):
    store, _, binding = _producer_store(tmp_path / "formal")
    original_open = Path.open
    observed = []
    def open(path, *args, **kwargs):
        if path.name.endswith(".tmp") and path.parent.name in {"blobs", "manifests"}:
            row = store.artifact_lifecycle._owner.database.read_one("SELECT state FROM publication_files WHERE relative_path=?",
                (path.relative_to(store.directory).as_posix(),))
            assert row is not None and row[0] == "owned"
            assert not path.exists()
            store.artifact_lifecycle.collect(_safe)
            assert row[0] == "owned"
            observed.append(path)
        return original_open(path, *args, **kwargs)
    try:
        monkeypatch.setattr(Path, "open", open)
        locator = store.save_formal_tool_result(binding["beichen_run_id"], {"body": "complete"})
        assert locator["schema_version"] == 2 and len(observed) == 2
        assert all(not path.exists() for path in observed)
        assert store.artifact_lifecycle._owner.database.read_one("SELECT count(*) FROM publication_files")[0] == 0
    finally:
        store.close()


def test_owned_stage_rename_delete_record_resumes_after_restart(tmp_path, monkeypatch):
    import core.beichen_hub.xingshi_graph.formal_artifact_lifecycle as module

    directory = tmp_path / "formal"
    marker = tmp_path / "crash.json"
    completed = subprocess.run([sys.executable, "-c", _CRASH_PRODUCER, str(directory), "blob_before_replace", str(marker)],
        cwd=Path(__file__).resolve().parents[2], capture_output=True, text=True, timeout=30)
    assert completed.returncode == 17, completed.stderr
    lifecycle = FormalArtifactLifecycle(directory)
    original_sync = module._sync_directory
    def fail(directory):
        if directory.name == "lifecycle_trash":
            raise OSError("crash after recorded stage rename")
        original_sync(directory)
    try:
        with monkeypatch.context() as fault:
            fault.setattr(module, "_sync_directory", fail)
            lifecycle.collect(_safe)
        row = lifecycle._owner.database.read_one("SELECT * FROM publication_files")
        assert row is not None and row["state"] == "delete_pending"
        assert not (directory / row["relative_path"]).exists()
        assert (directory / row["trash_path"]).exists()
    finally:
        lifecycle.close()
    reopened = FormalArtifactLifecycle(directory)
    try:
        reopened.collect(_safe)
        assert reopened._owner.database.read_one("SELECT count(*) FROM publication_files")[0] == 0
        assert not (directory / row["trash_path"]).exists()
    finally:
        reopened.close()


def test_schema_v1_is_migrated_in_place_and_unindexed_old_stages_are_not_claimed(tmp_path):
    directory = tmp_path / "formal"
    old_schema = _SCHEMA.removesuffix(_PUBLICATION_FILES_SCHEMA).replace(
        "declared_bytes INTEGER NOT NULL,\n    prior_bytes INTEGER NOT NULL", "declared_bytes INTEGER NOT NULL")
    old = SQLiteDatabase(directory / "lifecycle.sqlite3", schema_name="formal_artifact_lifecycle",
        supported_schema_version=1, schema_sql=old_schema, busy_timeout_ms=200)
    old.start()
    with old.transaction() as connection:
        connection.execute("INSERT INTO maintenance_cursors VALUES ('preserved-v1',37)")
    old.stop()
    unknown = directory / "tool_results" / "blobs" / ".old-unindexed-stage.tmp"
    unknown.parent.mkdir(parents=True, exist_ok=True)
    unknown.write_bytes(b"legacy unindexed temporary content")
    lifecycle = FormalArtifactLifecycle(directory)
    try:
        assert lifecycle.cursor("preserved-v1") == 37
        assert lifecycle._owner.database.read_one("SELECT value FROM schema_meta WHERE key='schema_version'")[0] == "2"
        lifecycle.collect(_safe)
        assert unknown.read_bytes() == b"legacy unindexed temporary content"
        assert "xingshi.formal.artifact_legacy_staging_unindexed" in lifecycle.diagnostics()
    finally:
        lifecycle.close()


def test_unknown_existing_final_journal_is_not_registered_or_removed(tmp_path):
    store, _, binding = _producer_store(tmp_path / "formal")
    try:
        index = store.material_resolver(binding)
        journal = Path(f"{index.path}-journal")
        journal.write_bytes(b"unowned journal")
        with pytest.raises(FormalArtifactLifecycleError, match="artifact_staging_unowned"):
            with store.artifact_lifecycle.publish(binding, f"view:{index.view_sha256}", "reading_index",
                (index.path,), index.path.stat().st_size + 4096, True, sqlite_write=True):
                pytest.fail("publication must not reach SQLite I/O")
        assert journal.read_bytes() == b"unowned journal"
        assert store.artifact_lifecycle._owner.database.read_one("SELECT count(*) FROM publication_files")[0] == 0
        store.artifact_lifecycle.collect(_safe)
        assert journal.read_bytes() == b"unowned journal"
    finally:
        store.close()


def test_existing_index_metadata_adoption_does_not_reserve_another_full_index(tmp_path, monkeypatch):
    import core.beichen_hub.xingshi_graph.formal_artifact_lifecycle as module

    store, metadata, binding = _producer_store(tmp_path / "formal")
    try:
        store.material_resolver(binding)
        second = XingshiFormalArtifactStore(store.directory)
        try:
            second_binding = second.register_admitted_formal_task_binding(binding["beichen_run_id"], metadata)
            monkeypatch.setattr(module.shutil, "disk_usage", lambda _path: SimpleNamespace(free=0))
            index = second.material_resolver(second_binding)
            assert index.row("events", "event-1")["summary"] == "original"
        finally:
            second.close()
    finally:
        store.close()


def test_pending_stage_bytes_already_on_disk_are_not_charged_to_free_twice(tmp_path, monkeypatch):
    import core.beichen_hub.xingshi_graph.formal_artifact_lifecycle as module

    store, _, binding = _producer_store(tmp_path / "formal")
    try:
        body = b"x" * 80
        digest = hashlib.sha256(body).hexdigest()
        final = store.directory / "tool_results" / "blobs" / f"{digest}.json"
        with store.artifact_lifecycle.publish(binding, f"content:{digest}", "tool_result_blob", (final,), 80, False) as publication:
            publication.staging_path.parent.mkdir(parents=True, exist_ok=True)
            publication.staging_path.write_bytes(body)
            monkeypatch.setattr(module.shutil, "disk_usage", lambda _path: SimpleNamespace(free=20))
            next_body = b"y" * 20
            next_digest = hashlib.sha256(next_body).hexdigest()
            next_final = store.directory / "tool_results" / "blobs" / f"{next_digest}.json"
            with store.artifact_lifecycle.publish(binding, f"content:{next_digest}", "tool_result_blob", (next_final,), 20, False) as next_publication:
                XingshiFormalArtifactStore._write_bytes_once(next_final, next_body, staging_path=next_publication.staging_path)
            os.replace(publication.staging_path, final)
        assert final.read_bytes() == body
    finally:
        store.close()


@pytest.mark.parametrize("role", ["stage", "stage_journal", "final_journal"])
def test_capacity_admission_tolerates_owned_stage_or_journal_disappearing_during_stat(tmp_path, monkeypatch, role):
    import core.beichen_hub.xingshi_graph.formal_artifact_lifecycle as module

    store, _, binding = _producer_store(tmp_path / "formal")
    try:
        index = store.material_resolver(binding)
        original_index = index.path.read_bytes()
        lifecycle = store.artifact_lifecycle
        with lifecycle.publish(binding, f"view:{index.view_sha256}", "reading_index", (index.path,),
            len(original_index) * 2 + 4096, True, sqlite_write=True) as publication:
            moving = {"stage": publication.staging_path,
                "stage_journal": Path(f"{publication.staging_path}-journal"),
                "final_journal": Path(f"{index.path}-journal")}[role]
            moving.write_bytes(original_index if role == "stage" else b"registered journal")
            original_stat = Path.stat
            original_exists = Path.exists
            vanished = []
            def disappear(path):
                if role == "stage":
                    os.replace(path, index.path)
                else:
                    path.unlink()
                vanished.append(path)
            def exists(path, *args, **kwargs):
                if path == moving and not vanished:
                    original_stat(path)
                    disappear(path)
                    return True
                return original_exists(path, *args, **kwargs)
            def stat(path, *args, **kwargs):
                if path == moving and kwargs.get("follow_symlinks", True) and not vanished:
                    original_stat(path, *args, **kwargs)
                    disappear(path)
                    return original_stat(path, *args, **kwargs)
                return original_stat(path, *args, **kwargs)
            body = b'{"body":"next complete result"}'
            digest = hashlib.sha256(body).hexdigest()
            final = store.directory / "tool_results" / "blobs" / f"{digest}.json"
            with monkeypatch.context() as race:
                race.setattr(Path, "stat", stat)
                race.setattr(Path, "exists", exists)
                race.setattr(module.shutil, "disk_usage", lambda _path: SimpleNamespace(free=1024 * 1024))
                with lifecycle.publish(binding, f"content:{digest}", "tool_result_blob", (final,),
                    len(body), False) as next_publication:
                    XingshiFormalArtifactStore._write_bytes_once(final, body, staging_path=next_publication.staging_path)
            assert vanished == [moving]
            assert not moving.exists()
        assert index.path.read_bytes() == original_index
        assert final.read_bytes() == body
        assert lifecycle._owner.failure is None
        assert lifecycle._owner.database.read_one("SELECT count(*) FROM publication_files")[0] == 0
    finally:
        store.close()


@pytest.mark.parametrize("error_type, error_number", [(PermissionError, errno.EACCES), (OSError, errno.EIO)],
    ids=["permission", "io"])
def test_capacity_admission_propagates_non_enoent_stage_stat_errors(tmp_path, monkeypatch, error_type, error_number):
    store, _, binding = _producer_store(tmp_path / "formal")
    try:
        lifecycle = store.artifact_lifecycle
        body = b'{"body":"pending complete result"}'
        digest = hashlib.sha256(body).hexdigest()
        final = store.directory / "tool_results" / "blobs" / f"{digest}.json"
        with lifecycle.publish(binding, f"content:{digest}", "tool_result_blob", (final,),
            len(body), False) as publication:
            publication.staging_path.parent.mkdir(parents=True, exist_ok=True)
            publication.staging_path.write_bytes(body)
            original_stat = Path.stat
            failure = error_type(error_number, "registered stage stat failed", str(publication.staging_path))
            def stat(path, *args, **kwargs):
                if path == publication.staging_path and kwargs.get("follow_symlinks", True):
                    raise failure
                return original_stat(path, *args, **kwargs)
            next_digest = "f" * 64
            next_final = final.with_name(f"{next_digest}.json")
            with monkeypatch.context() as fault:
                fault.setattr(Path, "stat", stat)
                with pytest.raises(error_type) as observed:
                    with lifecycle.publish(binding, f"content:{next_digest}", "tool_result_blob", (next_final,), 1, False):
                        pytest.fail("non-ENOENT I/O errors must not admit a new writer")
                assert observed.value is failure
            assert lifecycle._owner.failure is None
            assert publication.staging_path.read_bytes() == body
            assert not next_final.exists()
            os.replace(publication.staging_path, final)
        assert final.read_bytes() == body
    finally:
        store.close()


def test_binary_producer_never_unlinks_a_stage_it_failed_to_create(tmp_path):
    final = tmp_path / ("a" * 64 + ".json")
    temporary = final.with_name(f".{final.name}.{'0' * 32}.tmp")
    temporary.write_bytes(b"previous unowned file")
    with pytest.raises(FileExistsError):
        XingshiFormalArtifactStore._write_bytes_once(final, b"new complete result", staging_path=temporary)
    assert temporary.read_bytes() == b"previous unowned file"
    assert not final.exists()
