from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest

from tools.dev import workspace_duplicate_runtimes as tool


def test_recorded_partial_real_pairs_are_report_only(tmp_path):
    rows = {row["pair_id"]: row for row in tool.list_candidates(root=tmp_path)}
    assert set(rows) == {"r3f10", "r3f12"}
    assert all(row["status"] == "blocked" and "partially retired" in row["reason"] for row in rows.values())
    with pytest.raises(ValueError, match="new reviewed plan"):
        tool.selected(["r3f10"])


def test_round7_remaining_slots_only_accept_original_pair_order_and_bound_receipt():
    ids = ["r7u-r01", "r7u-s01"]
    plan = "r7-slot-prefix-23528-20261124"
    with pytest.raises(ValueError, match="allowlist"):
        tool.selected(ids)
    with pytest.raises(ValueError, match="ordered"):
        tool.selected(ids[::-1], plan)
    chosen = tool.selected(ids, plan)
    assert all(pair.source == ".validation/seal019-f01/installed-baseline/runtime" for _, pair in chosen)
    assert all(pair.closure.seal_role == "candidate" for _, pair in chosen)


def digest(raw):
    return hashlib.sha256(raw).hexdigest()


def idle():
    return [{"Name": "python.exe", "ProcessId": os.getpid(), "ExecutablePath": "synthetic-test", "CommandLine": "test"}]


@pytest.fixture
def fixture(tmp_path, monkeypatch):
    source = tmp_path / "build/r3a05"
    files = {"a.bin": b"first source bytes", "sub/b.bin": b"second source bytes"}
    for name, raw in files.items():
        path = source / "runtime" / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(raw)
    raw = json.dumps({"schema_version": 2, "platform": "windows-x86_64", "build_id": "a" * 64,
                      "runtime_directories": ["runtime/sub"], "program_files": [
                          {"path": "runtime/" + name, "size_bytes": len(content), "sha256": digest(content)}
                          for name, content in files.items()]}).encode()
    (source / tool.MANIFEST).write_bytes(raw)
    pairs = {}
    for name in ("r3f07", "r3f10", "r3f12"):
        target = tmp_path / f".validation/{name}/installed-baseline"
        shutil.copytree(source, target)
        (target / "data").mkdir()
        (target / "data/preserve.bin").write_bytes(b"never delete Data")
        (target.parent / "receipt.json").write_bytes(b"original evidence")
        pairs[name] = tool.Pair(target.relative_to(tmp_path).as_posix() + "/runtime", "build/r3a05/runtime", digest(raw), "a" * 64)
    (tmp_path / ".tmp").mkdir()
    monkeypatch.setattr(tool, "PAIRS", pairs)
    monkeypatch.setattr(tool, "PARTIAL", set())
    yield tmp_path, source, files
    assert tool.Pins._count == 0


def test_light_list_only_binds_metadata_without_runtime_walks_or_hashes(fixture, monkeypatch):
    root, _, _ = fixture
    monkeypatch.setattr(tool, "tree_members", lambda *_: pytest.fail("list walked runtime"))
    monkeypatch.setattr(tool.Pins, "hash", lambda *_: pytest.fail("list hashed runtime"))
    rows = tool.list_candidates(root)
    assert [row["pair_id"] for row in rows] == ["r3f07", "r3f10", "r3f12"]
    assert all(row["status"] == "candidate" and row["proof"] == "unverified/keep" and row["expected_files"] == 2 for row in rows)


def test_verification_hashes_the_one_source_once_for_all_explicit_targets(fixture, monkeypatch):
    root, source, files = fixture
    hashes = []
    original = tool.Pins.hash
    def observe(self, path, size, expected):
        hashes.append(path)
        return original(self, path, size, expected)
    monkeypatch.setattr(tool.Pins, "hash", observe)
    result = tool.verify_pairs(list(tool.PAIRS), root=root, process_reader=idle)
    assert result["status"] == "completed", result
    assert result["source_hash_passes"] == 1 and result["source_files_hashed"] == len(files)
    assert len([path for path in hashes if path.is_relative_to(source)]) == len(files)
    assert len(hashes) == 4 * len(files)
    assert all(row["state"] == "verified/not-deleted" and row["files_deleted"] == 0 for row in result["results"])
    assert all((root / pair.target).is_dir() for pair in tool.PAIRS.values())


@pytest.mark.parametrize("mutation,reason", [("extra-file", "member set"), ("extra-directory", "member set"),
                                            ("missing", "member set"), ("hash", "hash differs"), ("manifest", "manifests differ")])
def test_changed_targets_stop_without_deleting_any_original(fixture, mutation, reason):
    root, source, _ = fixture
    target = root / tool.PAIRS["r3f07"].target
    if mutation == "extra-file":
        (target / "unique.bin").write_bytes(b"unique, never delete")
    elif mutation == "extra-directory":
        (target / "unknown").mkdir()
    elif mutation == "missing":
        (target / "a.bin").unlink()
    elif mutation == "hash":
        (target / "a.bin").write_bytes(b"X" * len((target / "a.bin").read_bytes()))
    else:
        (target.parent / tool.MANIFEST).write_bytes(b"changed original manifest")
    result = tool.verify_pairs(["r3f07"], root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and reason in result["error"], result
    assert (source / "runtime/a.bin").is_file() and target.is_dir()


@pytest.mark.parametrize("where", ["target", "source", "unknown"])
def test_active_or_unlocatable_relevant_process_blocks_all_mutation(fixture, where):
    root, source, _ = fixture
    location = str(root / tool.PAIRS["r3f07"].target) if where == "target" else str(source)
    rows = idle() + [{"Name": "yichen.exe", "ProcessId": os.getpid() + 100_000,
                      "ExecutablePath": None if where == "unknown" else location, "CommandLine": None}]
    result = tool.verify_pairs(["r3f07"], root=root, process_reader=lambda: rows)
    assert result["status"] == "stopped/keep-remainder" and "process" in result["error"], result
    assert all((root / pair.target).is_dir() for pair in tool.PAIRS.values())


def test_hardlinked_source_is_not_a_reclaimable_independent_duplicate(fixture):
    root, source, _ = fixture
    os.link(source / "runtime/a.bin", root / "other-copy.bin")
    result = tool.verify_pairs(["r3f07"], root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and "hard-linked" in result["error"], result


def test_reparse_metadata_is_refused_before_any_member_hash(fixture, monkeypatch):
    root, _, _ = fixture
    path = root / tool.PAIRS["r3f07"].target / "a.bin"
    inode = path.lstat().st_ino
    linked = tool.wa.linked
    monkeypatch.setattr(tool.wa, "linked", lambda info: info.st_ino == inode or linked(info))
    monkeypatch.setattr(tool.Pins, "hash", lambda *_: pytest.fail("reparse member reached hash"))
    result = tool.verify_pairs(["r3f07"], root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and "reparse" in result["error"], result


def test_only_allowlisted_distinct_pairs_are_accepted(fixture):
    root, _, _ = fixture
    for ids in [[], ["../outside"], ["r3f07", "r3f07"], ["build/r3a05/runtime"]]:
        with pytest.raises(ValueError):
            tool.verify_pairs(ids, root=root, process_reader=idle)


def test_native_handle_budget_is_global_and_failure_releases_the_slots(fixture, monkeypatch):
    root, _, _ = fixture
    monkeypatch.setattr(tool, "MAX_OPEN_HANDLES", 2)
    result = tool.verify_pairs(["r3f07"], root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and "handle budget" in result["error"], result


@pytest.mark.skipif(os.name != "nt", reason="production apply requires Windows deletion handles")
def test_apply_deletes_only_byte_proved_runtime_and_preserves_source_data_and_evidence(fixture):
    root, source, files = fixture
    result = tool.apply_pairs(list(tool.PAIRS), root / ".tmp/result", root=root, process_reader=idle)
    assert result["status"] == "completed", result
    assert result["source_hash_passes"] == 1
    for name, pair in tool.PAIRS.items():
        target = root / pair.target
        assert not target.exists()
        assert (target.parent / "data/preserve.bin").read_bytes() == b"never delete Data"
        assert (target.parent.parent / "receipt.json").read_bytes() == b"original evidence"
        assert (target.parent / tool.MANIFEST).is_file()
        assert next(row for row in result["results"] if row["pair_id"] == name)["files_deleted"] == len(files)
    assert all((source / "runtime" / name).read_bytes() == raw for name, raw in files.items())
    assert json.loads((root / ".tmp/result/result.json").read_bytes()) == result


@pytest.mark.skipif(os.name != "nt", reason="production apply requires Windows deletion handles")
def test_partial_failure_stops_and_cannot_replay_missing_members(fixture, monkeypatch):
    root, source, _ = fixture
    monkeypatch.setattr(tool, "CHUNK_MEMBERS", 1)
    calls = 0
    def processes():
        nonlocal calls
        calls += 1
        if calls < 4:
            return idle()
        return idle() + [{"Name": "yichen.exe", "ProcessId": os.getpid() + 100_000,
                          "ExecutablePath": str(root / tool.PAIRS["r3f07"].target), "CommandLine": None}]
    result = tool.apply_pairs(["r3f07"], root / ".tmp/partial", root=root, process_reader=processes)
    assert result["status"] == "stopped/keep-remainder" and result["results"][0]["files_deleted"] == 1, result
    target = root / tool.PAIRS["r3f07"].target
    assert not (target / "a.bin").exists() and (target / "sub/b.bin").exists()
    again = tool.apply_pairs(["r3f07"], root / ".tmp/no-replay", root=root, process_reader=idle)
    assert again["status"] == "stopped/keep-remainder" and "member set" in again["error"], again
    assert all((source / "runtime" / name).is_file() for name in ("a.bin", "sub/b.bin"))


@pytest.mark.skipif(os.name != "nt", reason="production apply requires Windows host")
def test_apply_requires_new_scoped_evidence(fixture):
    root, _, _ = fixture
    with pytest.raises(ValueError, match="workspace .tmp"):
        tool.apply_pairs(["r3f07"], root / "outside", root=root, process_reader=idle)
    evidence = root / ".tmp/existing"
    evidence.mkdir()
    with pytest.raises(FileExistsError):
        tool.apply_pairs(["r3f07"], evidence, root=root, process_reader=idle)


@pytest.mark.skipif(os.name != "nt", reason="production apply requires Windows deletion handles")
def test_apply_preflights_every_selected_tree_before_deleting_any_member(fixture, monkeypatch):
    root, _, _ = fixture
    monkeypatch.setattr(tool, "CHUNK_MEMBERS", 1)
    unexpected = root / tool.PAIRS["r3f12"].target / "unique.bin"
    unexpected.write_bytes(b"never delete unique content")
    result = tool.apply_pairs(list(tool.PAIRS), root / ".tmp/preflight", root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and "member set" in result["error"], result
    assert all(row["files_deleted"] == 0 for row in result["results"])
    assert all((root / pair.target / "a.bin").is_file() for pair in tool.PAIRS.values())
    assert unexpected.read_bytes() == b"never delete unique content"


@pytest.mark.skipif(os.name != "nt", reason="production apply requires Windows deletion handles")
def test_late_hash_failure_deletes_no_unproved_member_in_any_target(fixture, monkeypatch):
    root, source, _ = fixture
    monkeypatch.setattr(tool, "CHUNK_MEMBERS", 1)
    changed = root / tool.PAIRS["r3f12"].target / "sub/b.bin"
    changed.write_bytes(b"X" * changed.stat().st_size)
    result = tool.apply_pairs(list(tool.PAIRS), root / ".tmp/hash-failure", root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and "hash differs" in result["error"], result
    assert all(row["files_deleted"] == 1 for row in result["results"])
    assert all((root / pair.target / "sub/b.bin").is_file() for pair in tool.PAIRS.values())
    assert (source / "runtime/sub/b.bin").read_bytes() == b"second source bytes"


@pytest.mark.skipif(os.name != "nt", reason="source writer exclusion requires Windows native handles")
def test_retained_source_cannot_be_changed_while_its_proof_is_consumed(fixture, monkeypatch):
    root, source, _ = fixture
    unlink = tool.Pins.unlink
    denied = []
    def consume(self, path):
        relative = path.relative_to(root / tool.PAIRS["r3f07"].target)
        with pytest.raises(OSError):
            (source / "runtime" / relative).write_bytes(b"not allowed")
        denied.append(path)
        return unlink(self, path)
    monkeypatch.setattr(tool.Pins, "unlink", consume)
    result = tool.apply_pairs(["r3f07"], root / ".tmp/source-locked", root=root, process_reader=idle)
    assert result["status"] == "completed" and len(denied) == 2, result


@pytest.mark.skipif(os.name != "nt", reason="occupied deletion admission requires Windows handles")
def test_occupied_target_member_stops_without_deleting_any_original(fixture):
    root, _, _ = fixture
    member = root / tool.PAIRS["r3f07"].target / "a.bin"
    with tool.Pins(root) as occupied:
        occupied.pin(member, directory=False)
        result = tool.apply_pairs(["r3f07"], root / ".tmp/occupied", root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and result["results"][0]["files_deleted"] == 0, result
    assert member.read_bytes() == b"first source bytes"


@pytest.mark.skipif(os.name != "nt", reason="exact directory disposition requires Windows handles")
def test_late_extra_member_is_never_removed_by_empty_directory_cleanup(fixture, monkeypatch):
    root, _, _ = fixture
    rmdir = tool.Pins.rmdir
    extras = []
    def interrupt(self, path):
        extra = path / "new-unique.bin"
        extra.write_bytes(b"never recurse")
        extras.append(extra)
        return rmdir(self, path)
    monkeypatch.setattr(tool.Pins, "rmdir", interrupt)
    result = tool.apply_pairs(["r3f07"], root / ".tmp/late-extra", root=root, process_reader=idle)
    assert result["status"] == "stopped/keep-remainder" and result["results"][0]["files_deleted"] == 2, result
    assert len(extras) == 1 and extras[0].read_bytes() == b"never recurse"


@pytest.fixture
def partial_fixture(fixture, monkeypatch):
    root, source, files = fixture
    ids = ("r3f10", "r3f12")
    removed = "a.bin"
    rows = []
    for name in ids:
        pair = tool.PAIRS[name]
        (root / pair.target / removed).unlink()
        ((root / pair.target).parent / "yichen.exe").write_bytes(b"fixture launcher")
        rows.append({"pair_id": name, "target": pair.target, "retained_source": pair.source,
                     "manifest_sha256": pair.manifest_sha256, "build_id": pair.build_id,
                     "state": "deleting/runtime-only", "files_deleted": 1, "logical_bytes_deleted": len(files[removed])})
    raw = json.dumps({"kind": "explicit_duplicate_runtime_only", "mode": "apply",
                      "status": "stopped/keep-remainder", "results": rows}).encode()
    path = root / ".tmp/prior-result.json"
    path.write_bytes(raw)
    plan = tool.PartialPlan(ids, path.relative_to(root).as_posix(), digest(raw), 1, len(files[removed]))
    monkeypatch.setattr(tool, "PARTIAL", set(ids))
    monkeypatch.setattr(tool, "PARTIAL_PLANS", {"reviewed": plan})
    return root, source, files, ids, path


@pytest.mark.parametrize("mutation,reason", [("receipt", "prior partial receipt changed"),
    ("returned-prefix", "member set"), ("extra-missing", "member set"), ("remaining-bytes", "hash differs")])
def test_partial_plan_rejects_unproved_remainder(partial_fixture, mutation, reason):
    root, _, files, ids, receipt = partial_fixture
    target = root / tool.PAIRS[ids[0]].target
    if mutation == "receipt":
        receipt.write_bytes(receipt.read_bytes() + b"\n")
    elif mutation == "returned-prefix":
        (target / "a.bin").write_bytes(files["a.bin"])
    elif mutation == "extra-missing":
        (target / "sub/b.bin").unlink()
    else:
        (target / "sub/b.bin").write_bytes(b"Z" * len(files["sub/b.bin"]))
    report = tool.run_pairs(ids, apply=False, root=root, partial_plan="reviewed", process_reader=idle)
    assert report["status"] == "stopped/keep-remainder" and reason in report["error"], report


@pytest.mark.skipif(os.name != "nt", reason="exact pinned runtime disposition requires Windows")
def test_partial_plan_explicit_apply_keeps_retained_source_and_original_receipt(partial_fixture, monkeypatch):
    root, source, files, ids, receipt = partial_fixture
    original_receipt = receipt.read_bytes()
    with pytest.raises(ValueError, match="exact ordered pair IDs"):
        tool.selected(ids[:1], "reviewed")
    subprocess.run(["git", "init", "--quiet"], cwd=root, check=True)
    unlink = tool.Pins.unlink
    def check_launcher_held(self, path):
        target = next(root / tool.PAIRS[name].target for name in ids if path.is_relative_to(root / tool.PAIRS[name].target))
        with pytest.raises(OSError):
            (target.parent / "yichen.exe").read_bytes()
        return unlink(self, path)
    monkeypatch.setattr(tool.Pins, "unlink", check_launcher_held)
    report = tool.run_pairs(ids, apply=True, root=root, evidence=root / ".tmp/new-result",
                            partial_plan="reviewed", process_reader=idle)
    assert report["status"] == "completed" and report["source_files_hashed"] == len(files), report
    assert report["launchers_held_read_only"] == len(ids)
    assert all(row["previously_deleted_files"] == row["files_deleted"] == 1 for row in report["results"])
    assert receipt.read_bytes() == original_receipt
    assert all((source / "runtime" / name).read_bytes() == content for name, content in files.items())
    for name in ids:
        target = root / tool.PAIRS[name].target
        assert not target.exists() and (target.parent / "data/preserve.bin").is_file()


def test_activity_requires_complete_fresh_snapshot_without_retrying_live_fixture(fixture, monkeypatch):
    root, _, _ = fixture
    pair = tool.PAIRS["r3f07"]
    other = os.getpid() + 100_000
    waiting = iter([frozenset({os.getpid()}), frozenset({os.getpid(), other}), frozenset({os.getpid(), other})])
    monkeypatch.setattr(tool, "process_ids", lambda: next(waiting))
    snapshots = iter([idle(), idle() + [{"ProcessId": other, "Name": "unrelated.exe"}]])
    activity = tool.Activity([("r3f07", pair)], root, lambda: next(snapshots))
    activity.cacheable = True
    activity.check()
    assert activity.stamp == {os.getpid(), other}
    active = tool.Activity([("r3f07", pair)], root, lambda: idle() + [{"ProcessId": other,
        "Name": "yichen.exe", "ExecutablePath": str(root / pair.target)}])
    with pytest.raises(ValueError, match="active process"):
        active.check()


@pytest.mark.parametrize("row,expected", [
    ({"name": "unrelated.exe"}, None),
    ({"name": "unrelated.exe", "command_scope_match": True}, "active process"),
    ({"name": "unrelated.exe", "executable": "I:\\yichen\\.validation\\case\\worker.exe"}, "active process"),
    ({"name": "postgres.exe", "same_snapshot_process": False}, "location unavailable"),
    ({"name": "msedgewebview2.exe", "command_line_available": False}, "WebView command line unavailable"),
])
def test_native_process_snapshot_blocks_active_or_unresolved_relevant_identity(row, expected):
    pid = os.getpid() + 100_000
    snapshot = {"snapshot_complete": True, "rows": [{"pid": pid, "command_scope_match": False, **row}]}
    args = (snapshot, {pid}, [".validation/case"])
    if expected:
        with pytest.raises(ValueError, match=expected):
            tool.native_snapshot_ids(*args)
    else:
        assert tool.native_snapshot_ids(*args) == {pid}
    assert tool.native_snapshot_ids(snapshot, set(), []) == {pid}


@pytest.mark.parametrize("mutation,reason", [(None, None), ("receipt", "receipt changed"),
    ("not-cold", "not a cold committed"), ("extra-target", "member set"), ("active-profile", "active process")])
def test_reviewed_upgrade_group_binds_the_cold_receipt_and_only_targets_the_exact_slot(fixture, monkeypatch, mutation, reason):
    root, source, _ = fixture
    seal = digest((source / tool.MANIFEST).read_bytes())
    build = "a" * 64
    fixture_name = "r4u-r01"
    scope = root / ".validation" / fixture_name
    slot = scope / "w/o/installed-baseline/.r" / build[:16]
    shutil.copytree(source, slot)
    # Permit an unsealed empty source directory, not unsealed target contents.
    (source / "runtime/empty-build-dir").mkdir()
    if mutation == "extra-target":
        (slot / "runtime/empty-local-dir").mkdir()
    cold = {"normal_exit": True, "cold_proved": mutation != "not-cold"}
    profile = "io.yichen.desktop.localtest.0000000000000001"
    proof = json.dumps({"status": "UPGRADE_COMMITTED_SCOPED_READBACK", "source": "regular",
        "no_external_provider_or_accounts": True, "seals": {"candidate_build": build, "candidate_manifest_sha256": seal},
        "exit": {"baseline": cold, "upgraded": cold}, "shell_profiles": [{"cold_proved": True,
            "identifier": f"io.yichen.desktop.localtest.{i:016x}"} for i in (1, 2)]}).encode()
    (scope / "e").mkdir()
    (scope / "e/receipt.json").write_bytes(proof + (b"\n" if mutation == "receipt" else b""))
    monkeypatch.setattr(tool, "COLD_UPGRADE_RECEIPTS", {fixture_name: digest(proof)})
    monkeypatch.setattr(tool, "UPGRADE_GROUPS", {"test": tool.UpgradeGroup("build/r3a05", seal, build, "candidate", (fixture_name,))})
    def processes():
        if mutation == "active-profile":
            return idle() + [{"Name": "msedgewebview2.exe", "ProcessId": os.getpid() + 100_000, "CommandLine": profile}]
        return idle()
    report = tool.run_pairs([], apply=False, root=root, process_reader=processes, reviewed_group="test")
    if reason:
        assert report["status"] == "stopped/keep-remainder" and reason in report["error"], report
    else:
        assert report["status"] == "completed" and report["results"][0]["files_verified"] == 2, report
    assert (slot / "runtime/a.bin").is_file() and (source / "runtime/a.bin").is_file()


def test_native_snapshot_birth_is_classified_on_the_next_check_not_assumed_idle(fixture, monkeypatch):
    root, _, _ = fixture
    own, new = os.getpid(), os.getpid() + 100_000
    live_sets = iter([frozenset({own}), frozenset({own, new}), frozenset({own, new}), frozenset({own, new})])
    monkeypatch.setattr(tool, "process_ids", lambda: next(live_sets))
    criteria = {"snapshot_complete": True}
    original = {"name": "python.exe", "pid": own}
    later = {"name": "worker.exe", "pid": new, "command_scope_match": True}
    records = "\n".join([json.dumps({**criteria, "rows": [original]}), json.dumps({**criteria, "rows": [original, later]})])
    observer = tool.NativeActivity(root, [root / ".validation/fixture"])
    observer.process = type("Observer", (), {"stdin": io.StringIO(), "stdout": io.StringIO(records)})()
    observer.check()
    assert observer.stamp == {own}
    with pytest.raises(ValueError, match="active process"):
        observer.check()


@pytest.mark.parametrize("kind,valid", [("fresh", True), ("fresh", False), ("profile", True), ("profile", False)])
def test_reviewed_program_copy_requires_exact_no_start_or_program_only_evidence(fixture, monkeypatch, kind, valid):
    root, source, _ = fixture
    build = "a" * 64
    seal = digest((source / tool.MANIFEST).read_bytes())
    scope = root / ".validation/passed-program-copy"
    install = scope / "program"
    shutil.copytree(source, install)
    proof = scope / "evidence.json"
    if kind == "fresh":
        raw = json.dumps({"kind": "internal_release_fresh_acceptance", "status": "passed", "application_starts": int(not valid),
                          "old_data_inherited": False, "installed_program": str(install), "build_id": build, "manifest_sha256": seal}).encode()
    else:
        raw = (json.dumps({"event": "started", "detail": {"build_id": build, "output_root": str(scope),
            "scope": "cached public program only; no installation, activation, or Data"}}) + "\n" +
            json.dumps({"event": "outcome", "ok": valid})).encode()
    proof.write_bytes(raw)
    copy = tool.ProgramCopy(install.relative_to(root).as_posix(), scope.relative_to(root).as_posix(),
                            proof.relative_to(root).as_posix(), digest(raw), kind)
    monkeypatch.setattr(tool, "PROGRAM_GROUPS", {"test": ("build/r3a05/runtime", seal, build, (copy,))})
    report = tool.run_pairs([], apply=False, root=root, process_reader=idle, reviewed_group="test")
    assert (report["status"] == "completed") == valid, report
    assert (install / "runtime/a.bin").is_file() and (source / "runtime/a.bin").is_file()
