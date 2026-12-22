import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import time
from types import SimpleNamespace

import pytest
from tools.dev import workspace_artifacts as wa
from tools.dev import workspace_detached_copies as detached


def policy(**overrides):
    return {"protected_builds": ["r6d01"], "retired_install_volumes": {},
            "debug_symbols_keep_per_crate": 2, "debug_symbol_min_age_days": 3,
            "scratch_min_age_days": 2, **overrides}


@pytest.mark.parametrize("delivery", ["r4d02", "v019d01"])
def test_retired_only_exact_volume_preserves_receipts_and_modified_bytes(tmp_path, delivery):
    folder = tmp_path / "build" / delivery
    folder.mkdir(parents=True)
    content = b"fixture"
    volume = folder / "program.zip.001"
    volume.write_bytes(content)
    digest = lambda b: hashlib.sha256(b).hexdigest()
    raw = json.dumps({"kind": "installer_whole_program_archive", "program": {"format": "7zip_split_zip",
        "parts": [{"name": volume.name, "size_bytes": len(content), "sha256": digest(content)}]}}).encode()
    receipt = folder / "installer-program.json"
    receipt.write_bytes(raw)
    unrelated = folder / "identity.json"
    unrelated.write_bytes(content)
    rules = policy(retired_install_volumes={delivery: digest(raw)})
    issues = []
    targets = wa.candidates(tmp_path, rules, time.time(), issues)
    assert not issues and [x.path for x in targets] == [volume]
    volume.write_bytes(b"changed")
    targets = wa.candidates(tmp_path, rules, time.time(), [])
    with pytest.raises(ValueError, match="receipt"):
        wa.remove(tmp_path, targets[0])
    volume.write_bytes(content)
    wa.remove(tmp_path, wa.candidates(tmp_path, rules, time.time(), [])[0])
    assert not volume.exists() and receipt.read_bytes() == raw and unrelated.read_bytes() == content
    with pytest.raises(ValueError):
        wa.candidates(tmp_path, policy(protected_builds=[delivery], retired_install_volumes={delivery: digest(raw)}), time.time(), [])


def test_completed_explicit_retirements_do_not_enter_default_cleanup(tmp_path):
    rules = json.loads((wa.ROOT / wa.POLICY).read_text(encoding="utf-8"))
    closed = [entry for entry in rules["completed_explicit_retirements"]
              if set(entry["descriptor_sha256_by_build"]) == {"p22u1", "p22u2"}]
    assert len(closed) == 1 and closed[0]["receipt"].endswith("/formal-retirement-20261127.json")
    for name in closed[0]["descriptor_sha256_by_build"]:
        assert name not in rules["retired_install_volumes"]
        folder = tmp_path / "build" / name
        folder.mkdir(parents=True)
        (folder / "installer-program.json").write_bytes(b"historical and outside automatic scope")
        (folder / "program.zip.001").write_bytes(b"not an automatic candidate")
    issues = []
    assert not wa.candidates(tmp_path, rules, time.time(), issues)
    assert not issues


def test_keep_two_newest_debug_files_hardlinks_and_active_compilers(tmp_path):
    folder = tmp_path / "target/debug/deps"
    folder.mkdir(parents=True)
    for i in range(5):
        p = folder / f"crate-{i:016x}.pdb"
        p.write_bytes(b"pdb")
        os.utime(p, (100_000_000+i, 100_000_000+i))
        if i == 1:
            os.link(p, tmp_path / "linked.pdb")
    targets = wa.candidates(tmp_path, policy(), time.time(), [])
    assert [t.path.name for t in targets] == [f"crate-{i:016x}.pdb" for i in (0,2)]
    assert wa.busy(targets[0], [{"ProcessId": 0, "Name": "cargo.exe"}], tmp_path)


def test_finished_scratch_requires_closed_job_and_never_erases_a_retained_marker(tmp_path):
    run = tmp_path / wa.RUNS / ("a" * 32)
    scratch = run / "scratch"
    scratch.mkdir(parents=True)
    (scratch / "data").mkdir()
    receipt = run / "result.json"
    record = {"schema":1, "run":run.name, "exit":1}
    receipt.write_text(json.dumps(record))
    later = time.time() + 5 * wa.DAY
    assert not wa.candidates(tmp_path, policy(), later, [])
    receipt.write_text(json.dumps({**record, "job_closed":True}))
    target, = wa.candidates(tmp_path, policy(), later, [])
    assert target.size is None and "retained marker" in target.keep_reason
    with pytest.raises(ValueError, match="retained"):
        wa.remove(tmp_path, target)
    assert receipt.exists() and (scratch / "data").exists()


def test_finished_scratch_counts_only_observed_bytes_and_rebinds_the_job(tmp_path):
    run = tmp_path / wa.RUNS / ("7" * 32)
    scratch = run / "scratch"
    (scratch / "sub").mkdir(parents=True)
    payload = scratch / "sub" / "generated"
    payload.write_bytes(b"job-output")
    receipt = run / "result.json"
    record = {"schema": 1, "run": run.name, "exit": 0, "job_closed": True}
    future = time.time() + 5 * wa.DAY
    for invalid in ([], {**record, "schema": True}, {**record, "run": "3" * 32}, {**record, "exit": False}):
        receipt.write_text(json.dumps(invalid))
        assert not wa.candidates(tmp_path, policy(), future, [])
    receipt.write_text(json.dumps(record))
    target, = wa.candidates(tmp_path, policy(), future, [])
    assert target.size == len(b"job-output") and not target.keep_reason
    payload.write_bytes(b"longer-job-output")
    with pytest.raises(ValueError, match="contents changed"):
        wa.remove(tmp_path, target)
    target, = wa.candidates(tmp_path, policy(), future, [])
    receipt.write_text(json.dumps({**record, "job_closed": False}))
    with pytest.raises(ValueError, match="job receipt changed"):
        wa.remove(tmp_path, target)
    receipt.write_text(json.dumps({**record, "exit": 1}))
    failed, = wa.candidates(tmp_path, policy(), future, [])
    with pytest.raises(ValueError, match="failed job"):
        wa.remove(tmp_path, failed)
    assert payload.exists()
    receipt.write_text(json.dumps(record))
    os.link(payload, tmp_path / "retained-copy")
    linked, = wa.candidates(tmp_path, policy(), future, [])
    assert linked.size is None and "hard-linked" in linked.keep_reason
    assert payload.exists()


def test_same_size_scratch_substitution_and_later_preservation_stop_cleanup(tmp_path, purge_workspace):
    _, source = purge_workspace
    rules = json.loads(source.read_bytes())
    run = tmp_path / wa.RUNS / ("5" * 32)
    payload = purge_fixture(tmp_path, (run / "scratch/sub/temp").relative_to(tmp_path))
    receipt = {"schema": 1, "run": run.name, "exit": 0, "job_closed": True}
    (run / "result.json").write_text(json.dumps(receipt))
    future = time.time() + 5 * wa.DAY
    original, = wa.candidates(tmp_path, rules, future, [])
    replacement = purge_fixture(tmp_path, "replacement")
    stamp = payload.stat().st_mtime_ns
    os.utime(replacement, ns=(stamp, stamp))
    replacement.replace(payload)
    with pytest.raises(ValueError, match="contents changed"):
        wa.remove(tmp_path, original)
    rules["zones"]["C"].append(payload.relative_to(tmp_path).as_posix())
    held, = wa.candidates(tmp_path, rules, future, [])
    assert held.size is None and "protected Zone C" in held.keep_reason
    with pytest.raises(ValueError, match="protected Zone C"):
        wa.remove(tmp_path, held)
    assert payload.exists()


def test_clean_summary_excludes_blocked_and_tracked_bytes(tmp_path, purge_workspace, monkeypatch, capsys):
    cli, _ = purge_workspace
    tracked = f"{wa.RUNS}/{'b' * 32}/scratch/generated"
    for name in ("a", "b", "c"):
        run = tmp_path / wa.RUNS / (name * 32)
        entry = purge_fixture(tmp_path, (run / "scratch/generated").relative_to(tmp_path))
        record = {"schema": 1, "run": run.name, "exit": int(name == "c"), "job_closed": True}
        receipt = run / "result.json"
        receipt.write_text(json.dumps(record))
        for path in (entry.parent, receipt):
            os.utime(path, (1_500_000_000, 1_500_000_000))
    monkeypatch.setattr(wa.subprocess, "check_output", lambda *a, **k: tracked.encode() + b"\0")
    assert cli("clean") == 0
    rows = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    assert [r["state"] for r in rows[:-1]] == ["eligible", "tracked/keep", "blocked/keep"]
    assert rows[-1]["eligible_logical_bytes"] == 4096 and rows[-1]["deleted_items"] == 0
    assert len(list((tmp_path / wa.RUNS).glob("*/scratch/generated"))) == 3
    assert cli("clean", "--apply") == 0
    applied = [json.loads(line) for line in capsys.readouterr().out.splitlines()]
    assert [r["state"] for r in applied[:-1]] == ["deleted", "tracked/keep", "blocked/keep"]
    assert applied[-1]["deleted_items"] == 1 and applied[-1]["eligible_logical_bytes"] == 4096
    assert len(list((tmp_path / wa.RUNS).glob("*/scratch/generated"))) == 2
    assert len(list((tmp_path / wa.RUNS).glob("*/result.json"))) == 3


def test_cleanup_rejects_escaped_and_substituted_paths(tmp_path):
    for p in [tmp_path, tmp_path / "../outside", tmp_path.parent / "unrelated"]:
        with pytest.raises(ValueError):
            wa.plain(tmp_path, p, directory=True)
    p = tmp_path / "artifact.pdb"
    p.write_bytes(b"original")
    old = wa.Target(p, "obsolete-debug-symbol", wa.identity(p.stat()), 8)
    p.write_bytes(b"replacement")
    with pytest.raises(ValueError, match="changed"):
        wa.remove(tmp_path, old)


def test_inventory_lists_root_files_and_local_cache_but_never_offers_them_for_deletion(tmp_path):
    (tmp_path / "loose.log").write_bytes(b"abc")
    (tmp_path / ".cache/npm").mkdir(parents=True)
    (tmp_path / "node_modules").mkdir()
    (tmp_path / ".codex-test").mkdir()
    (tmp_path / ".codex-test/old-output").write_bytes(b"legacy")
    entries = [r for r in wa.catalog(tmp_path, policy(), True) if "path" in r]
    rows = {r["path"]: r for r in entries}
    assert len(rows) == len(entries)
    assert rows[".codex-test"]["state"] == "legacy-review" and rows[".codex-test"]["logical_bytes"] == 6
    assert rows["loose.log"] == {"path": "loose.log", "state": "root-file/keep", "logical_bytes": 3}
    assert rows[".cache/npm"]["state"] == "review/keep"
    assert rows["node_modules"]["state"] == "tool-dependencies/keep"
    assert not wa.candidates(tmp_path, policy(), time.time(), [])
    compact = list(wa.compact_catalog(rows.values()))
    assert {"scope": ".", "state": "root-file/keep", "listed_entries": 1} in compact


@pytest.fixture
def cargo_cache(tmp_path):
    cache = tmp_path / wa.CARGO_INCREMENTAL
    cache.mkdir(parents=True)
    (cache / "unit.o").write_bytes(b"object")
    (cache.parent / ".cargo-lock").touch()
    subprocess.run(["git", "init", "--quiet"], cwd=tmp_path, check=True)
    return cache


def incremental_receipt(root):
    receipt, = (root / ".validation").glob("cargo-incremental-*.jsonl")
    started, outcome = [json.loads(line) for line in receipt.read_text(encoding="utf-8").splitlines()]
    assert started["event"] == "started" and outcome["event"] == "outcome"
    assert started["absolute_path"] == str(root / wa.CARGO_INCREMENTAL)
    return outcome


@pytest.mark.skipif(os.name != "nt", reason="Windows Cargo lock")
def test_incremental_cli_is_opt_in_and_keeps_all_siblings(tmp_path, cargo_cache, monkeypatch, capsys):
    kept = {"target/debug/.cargo-lock": b"", "target/debug/helper.exe": b"unique",
            "target/debug/deps/dependency": b"dependency", "target/release/incremental/other.o": b"release"}
    for path, data in kept.items():
        item = tmp_path / path
        item.parent.mkdir(parents=True, exist_ok=True)
        item.write_bytes(data)
    assert not wa.candidates(tmp_path, policy(), time.time(), [])
    monkeypatch.setattr(wa, "ROOT", tmp_path)
    monkeypatch.setattr(wa, "active_processes", lambda: [{"Name": "other.exe", "ProcessId": 0}])
    command = ["workspace_artifacts.py", "clean", "--cargo-incremental"]
    monkeypatch.setattr(sys, "argv", command)
    assert wa.main() == 0
    plan = [json.loads(line) for line in capsys.readouterr().out.splitlines()][0]
    assert plan == {"path": wa.CARGO_INCREMENTAL, "kind": "cargo-incremental", "state": "eligible", "bytes": 6}
    assert not (tmp_path / ".validation").exists() and (cargo_cache / "unit.o").is_file()
    monkeypatch.setattr(sys, "argv", [*command, "--apply"])
    assert wa.main() == 0
    assert not cargo_cache.exists() and all((tmp_path / path).read_bytes() == data for path, data in kept.items())
    outcome = incremental_receipt(tmp_path)
    assert outcome["state"] == "deleted" and outcome["bytes"] == 6 and not outcome["issues"]


@pytest.mark.skipif(os.name != "nt", reason="Windows Cargo lock")
@pytest.mark.parametrize("blocker, error", [("tracked", "tracked path"), ("owner", "retained marker"),
    ("no-lock", ".cargo-lock"), ("cargo.exe", "active Cargo"), ("rustc.exe", "active Cargo"),
    ("ninja.exe", "active Cargo"), ("cdb.exe", "active Cargo"), ("helper.exe", "active Cargo")])
def test_incremental_apply_reports_blockers_without_deleting(tmp_path, cargo_cache, blocker, error, monkeypatch):
    if blocker == "tracked":
        subprocess.run(["git", "add", "-f", "--", wa.CARGO_INCREMENTAL], cwd=tmp_path, check=True)
        monkeypatch.setenv("GIT_INDEX_FILE", str(tmp_path / "empty-index"))
    elif blocker == "owner":
        (cargo_cache / "Owner.JSON").write_text("{}", encoding="utf-8")
    elif blocker == "no-lock":
        (cargo_cache.parent / ".cargo-lock").unlink()
    row = {"Name": blocker, "ProcessId": 0}
    if blocker == "helper.exe":
        row["ExecutablePath"] = str(cargo_cache.parent / blocker)
    monkeypatch.setattr(wa, "active_processes", lambda: [row])
    assert wa.clean_cargo_incremental(tmp_path, True) == 1
    assert (cargo_cache / "unit.o").read_bytes() == b"object"
    outcome = incremental_receipt(tmp_path)
    assert outcome["state"] == "blocked/keep" and error in outcome["issues"][0]


@pytest.mark.parametrize("position", ["parent", "inside"])
def test_incremental_rejects_reparse_point_before_deleting(tmp_path, cargo_cache, position, capsys, monkeypatch):
    marked = cargo_cache.parent if position == "parent" else cargo_cache / "unreviewed"
    marked.mkdir(exist_ok=True)
    artifact = marked / "unique.bin"
    artifact.write_bytes(b"keep")
    # Inject a reparse attribute for this exact entry without needing link privileges.
    os.utime(marked, (946684800, 946684800))
    marked_mtime = marked.stat().st_mtime_ns
    is_linked = wa.linked

    def linked_with_reparse_point(info):
        if info.st_mtime_ns == marked_mtime:
            info = SimpleNamespace(st_mode=info.st_mode, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT)
        return is_linked(info)

    monkeypatch.setattr(wa, "linked", linked_with_reparse_point)
    assert wa.clean_cargo_incremental(tmp_path, False) == 1
    assert "non-ordinary" in capsys.readouterr().out and artifact.read_bytes() == b"keep"


@pytest.mark.skipif(os.name != "nt", reason="Win32 Cargo lock interoperability")
def test_incremental_refuses_cargo_lockfileex_contention(tmp_path, cargo_cache):
    import ctypes
    from ctypes import wintypes
    import msvcrt

    class Overlapped(ctypes.Structure):
        _fields_ = [("internal", ctypes.c_size_t), ("internal_high", ctypes.c_size_t),
                    ("offset", wintypes.DWORD), ("offset_high", wintypes.DWORD), ("event", wintypes.HANDLE)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    lock_ex = kernel.LockFileEx
    lock_ex.argtypes = [wintypes.HANDLE, *[wintypes.DWORD] * 4, ctypes.POINTER(Overlapped)]
    lock_ex.restype = wintypes.BOOL
    with (cargo_cache.parent / ".cargo-lock").open("r+b") as existing:
        handle = msvcrt.get_osfhandle(existing.fileno())
        assert lock_ex(handle, 3, 0, 0xFFFFFFFF, 0xFFFFFFFF, ctypes.byref(Overlapped()))
        assert wa.clean_cargo_incremental(tmp_path, True) == 1
    assert (cargo_cache / "unit.o").is_file()
    outcome = incremental_receipt(tmp_path)
    assert outcome["state"] == "blocked/keep" and "WinError 33" in outcome["issues"][0]


@pytest.mark.skipif(os.name != "nt", reason="Windows Cargo lock")
def test_incremental_keeps_lock_and_records_partial_delete_once(tmp_path, cargo_cache, monkeypatch):
    (cargo_cache / "other.o").touch()
    lock = cargo_cache.parent / ".cargo-lock"
    attempts = []

    def remove_some(path):
        attempts.append(path)
        with pytest.raises(PermissionError):
            lock.rename(lock.with_name("unexpected-lock"))
        (path / "unit.o").unlink()
        raise PermissionError("in use")

    monkeypatch.setattr(wa.shutil, "rmtree", remove_some)
    monkeypatch.setattr(wa, "active_processes", lambda: [{"Name": "other.exe", "ProcessId": 0}])
    assert wa.clean_cargo_incremental(tmp_path, True) == 1
    assert attempts == [cargo_cache] and lock.exists() and (cargo_cache / "other.o").exists()
    outcome = incremental_receipt(tmp_path)
    assert outcome["state"] == "failed/keep-remainder" and outcome["issues"] == ["in use"]


@pytest.mark.skipif(os.name != "nt", reason="Windows job object")
def test_run_contains_temp_and_preserves_nonzero_exit(tmp_path):
    code = "import os,sys; from pathlib import Path; assert Path(os.environ['TEMP']).is_relative_to(Path.cwd()); sys.exit(7)"
    assert wa.run_local(tmp_path, [sys.executable, "-B", "-c", code]) == 7
    receipt, = (tmp_path / wa.RUNS).glob("*/result.json")
    assert json.loads(receipt.read_bytes())["job_closed"] is True


@pytest.fixture
def purge_workspace(tmp_path, monkeypatch):
    policy_path = tmp_path / wa.POLICY
    policy_path.parent.mkdir()
    policy_path.write_bytes((wa.ROOT / wa.POLICY).read_bytes())
    monkeypatch.setattr(wa, "ROOT", tmp_path)
    monkeypatch.setattr(wa, "active_processes", lambda: [{"Name": "idle.exe", "ProcessId": 0}])

    def cli(*args):
        monkeypatch.setattr(sys, "argv", ["workspace_artifacts.py", *args])
        return wa.main()

    return cli, policy_path


def purge_fixture(root, name):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(b"x" * 4096)
    return path


def test_catalog_separates_work_slots_from_protected_or_unattributed_footprints(tmp_path, purge_workspace, capsys):
    cli, source = purge_workspace
    assert cli("slot", "ordinary", "--owner", "desktop", "--purpose", "non-public fixture name") == 0
    capsys.readouterr()
    root = tmp_path / ".work"
    purge_fixture(tmp_path, ".work/ordinary/output.bin")
    purge_fixture(tmp_path, ".work/no-marker/blob")
    purge_fixture(tmp_path, ".work/ugproof-0123456789ab/i/.yu/retained")
    purge_fixture(tmp_path, ".work/j07/preserved")
    purge_fixture(tmp_path, ".work/partial/record")
    purge_fixture(tmp_path, ".work/wrong/" + wa.SLOT_MARKER)
    purge_fixture(tmp_path, "work/other/sample")
    ledger = ".validation/new-round/windows-test-closeout.json"
    purge_fixture(tmp_path, ledger)
    rules = json.loads(source.read_bytes())
    rules["zones"]["C"].append(".work/partial/record")
    rows = {r["path"]: r for r in wa.catalog(tmp_path, rules, True) if "path" in r}
    marked = rows[".work/ordinary"]
    assert marked["state"] == "marked-slot/review" and marked["zone"] == "D"
    assert marked["logical_bytes"] == 4096 + (root / "ordinary" / wa.SLOT_MARKER).stat().st_size
    assert rows[".work/ugproof-0123456789ab"]["zone"] == "C" and rows[".work/j07"]["state"] == "pinned/keep"
    assert rows[".work/no-marker"]["state"] == "unmarked/keep"
    assert rows[".work/wrong"]["state"] == "invalid-slot/keep"
    assert rows[".work/partial"]["state"] == "mixed-protected/keep"
    assert rows["work/other"]["state"] == "review/keep"
    assert "non-public fixture name" not in json.dumps(rows)
    assert not wa.candidates(tmp_path, rules, time.time(), [])
    compact = list(wa.compact_catalog(rows.values()))
    assert any(row.get("scope") == ".work" for row in compact)
    assert any(row.get("registration") == ledger and row["closeout"] == "registered/review" for row in compact)


def test_purge_default_measures_all_four_scopes_without_writing(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    assert cli("slot", "sample", "--owner", "desktop", "--purpose", "test fixture") == 0
    capsys.readouterr()
    marker = tmp_path / ".work/sample" / wa.SLOT_MARKER
    record = json.loads(marker.read_bytes())
    assert record == {"schema": 1, "slot": "sample", "owner": "desktop", "purpose": "test fixture",
                      "created_at_utc": record["created_at_utc"]}
    assert wa.datetime.fromisoformat(record["created_at_utc"]).utcoffset().total_seconds() == 0
    payloads = [purge_fixture(tmp_path, name) for name in
                (".work/sample/fixture", f"{wa.RUNS}/closed/scratch/data/blob",
                 "target/debug/debugger.pdb", "var/test/generated.log")]
    (payloads[1].parents[2] / "result.json").write_text('{"job_closed": true}')
    assert cli("purge") == 0
    preview = capsys.readouterr().out
    assert "Targets: 4" in preview and "Skipped: 0" in preview
    assert f"({16384 + marker.stat().st_size:,} bytes)" in preview
    assert "Drive Free Before vs. After:" in preview and all(path.is_file() for path in payloads)
    assert cli("purge", "--debug-target", "--var-test") == 0
    assert "Targets: 2" in capsys.readouterr().out
    assert cli("purge", "--slots", "--all-disposable") == 0
    assert "Targets: 4" in capsys.readouterr().out


@pytest.mark.parametrize("name", ["../outside", "nested/slot", "CON.log", "test.", "C:drive"])
def test_slot_rejects_unsafe_names_without_creating_root(tmp_path, purge_workspace, name):
    cli, _ = purge_workspace
    assert cli("slot", name) == 1
    assert not (tmp_path / ".work").exists()


def test_old_upgrade_and_mixed_evidence_are_not_disposable_even_if_marked(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    names = ("u24-e6ce283d", "u24-01a282a4", "u24-0f14ea62", "u25local", "u25net",
             "qa023-delta-proof-w23t03", "qa023-desktop-1202", "note-conversion-20261207", "ugproof-123456789abc",
             "j07", "content-index-review-qa", "resource-index-review-book-20261208", "qa023-integrate-1204f",
             "resource-shell-content-receipt", "resource-shell-" + "a" * 32)
    for name in names:
        marker = purge_fixture(tmp_path, f".work/{name}/{wa.SLOT_MARKER}")
        marker.write_text(json.dumps({"schema": 1, "slot": name, "owner": "desktop",
                                      "purpose": "old test", "created_at_utc": "2026-12-01"}))
    assert cli("purge", "--slots") == 0
    output = capsys.readouterr().out
    assert "Targets: 0" in output and output.count("overlaps protected Zone C") == len(names)
    assert cli("purge", "--slot-name", names[0], "--apply") == 1
    assert cli("purge", "--slot-name", names[-1], "--apply") == 1
    assert all((tmp_path / ".work" / name / wa.SLOT_MARKER).exists() for name in names)


def test_named_slots_are_exact_and_do_not_implicitly_add_other_scopes(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    for name in ("sample", "sample-next", "second"):
        assert cli("slot", name) == 0
    retained = [purge_fixture(tmp_path, path) for path in
                (".work/sample-next/payload", "target/debug/cache", "var/test/old")]
    capsys.readouterr()
    args = ("purge", "--slot-name", "sample", "--slot-name", "second")
    assert cli(*args) == 0
    preview = capsys.readouterr().out
    assert "Targets: 2" in preview and "sample-next" not in preview
    assert (tmp_path / ".work/sample").is_dir()
    assert cli(*args, "--apply") == 0
    assert not any((tmp_path / ".work" / name).exists() for name in ("sample", "second"))
    assert all(path.is_file() for path in retained)


@pytest.mark.parametrize("extra", [("--slot-name", name) for name in
                         ("", "missing", "*", "sample", "SamPle", "../outside", "NUL.log", "bad.")]
                         + [(flag,) for flag in ("--all-disposable", "--slots", "--managed-scratch", "--debug-target")])
def test_invalid_named_slot_set_stops_before_deletion(tmp_path, purge_workspace, extra):
    cli, _ = purge_workspace
    assert cli("slot", "sample") == 0
    payload = purge_fixture(tmp_path, ".work/sample/payload")
    assert cli("purge", "--slot-name", "sample", *extra, "--apply") == 1
    assert payload.exists()


def test_named_slots_detect_changed_ownership_and_stop(tmp_path, purge_workspace, monkeypatch):
    cli, _ = purge_workspace
    assert cli("slot", "first") == cli("slot", "next") == 0
    original = wa.purge_size
    def change_marker(path, check_directory):
        measured = original(path, check_directory)
        marker = path / wa.SLOT_MARKER
        marker.write_text(json.dumps({**json.loads(marker.read_bytes()), "owner": "another run"}))
        return measured
    monkeypatch.setattr(wa, "purge_size", change_marker)
    assert cli("purge", "--slot-name", "first", "--slot-name", "next", "--apply") == 1
    assert all((tmp_path / ".work" / name / wa.SLOT_MARKER).exists() for name in ("first", "next"))


def test_purge_apply_respects_ownership_and_preserves_evidence(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    assert cli("slot", "owned") == 0
    assert cli("slot", "owned") == 1
    purge_fixture(tmp_path, ".work/owned/payload")
    unmanaged = purge_fixture(tmp_path, ".work/unmarked/payload")
    retained = [purge_fixture(tmp_path, name) for name in (
        "tools/generated", "target/release/cache", "var/vendor/cache", ".validation/proof.json",
        ".validation/unclassified/large.bin", f"{wa.RUNS}/closed/evidence/trace",
        f"{wa.RUNS}/active/scratch/process.log", f"{wa.RUNS}/missing/scratch/temp")]
    for folder, closed in (("closed", True), ("active", False)):
        receipt = tmp_path / wa.RUNS / folder / "result.json"
        receipt.write_text(json.dumps({"job_closed": closed}))
        retained.append(receipt)
    for marker in ("data/payload", "testdata/payload", "identity/payload",
                   "receipt.json", "yichen-release-manifest.json"):
        file = purge_fixture(tmp_path, f"{wa.RUNS}/closed/scratch/{marker}")
        file.chmod(stat.S_IREAD)
    assert cli("purge", "--slots", "--managed-scratch", "--apply") == 0
    assert not (tmp_path / ".work/owned").exists() and not (tmp_path / wa.RUNS / "closed/scratch").exists()
    assert all(path.is_file() for path in [unmanaged, *retained])
    output = capsys.readouterr().out
    assert "Targets: 2" in output and "Skipped: 3" in output
    assert "slot marker missing" in output and "job not closed" in output and "job receipt missing" in output


@pytest.mark.parametrize("overlap", [".work", ".work/owned", ".WORK/OWNED/payload", ".work/*/payload"])
def test_purge_rejects_any_overlap_with_protected_zones(tmp_path, purge_workspace, capsys, overlap):
    cli, policy_path = purge_workspace
    assert cli("slot", "owned") == 0
    payload = purge_fixture(tmp_path, ".work/owned/payload")
    rules = json.loads(policy_path.read_bytes())
    rules["zones"]["C"].append(overlap)
    policy_path.write_text(json.dumps(rules))
    assert cli("purge", "--slots", "--apply") == 0
    assert payload.exists() and "overlaps protected Zone C" in capsys.readouterr().out


def test_purge_skips_busy_targets_and_rechecks_after_measurement(tmp_path, purge_workspace, monkeypatch, capsys):
    cli, _ = purge_workspace
    assert cli("slot", "busy") == cli("slot", "late") == cli("slot", "idle") == 0
    executable = purge_fixture(tmp_path, ".work/busy/app.exe")
    late = purge_fixture(tmp_path, ".work/late/payload")
    idle = purge_fixture(tmp_path, ".work/idle/payload")
    debug = purge_fixture(tmp_path, "target/debug/obj")
    var_test = purge_fixture(tmp_path, "var/test/obj")
    initial = [{"Name": "app.exe", "ProcessId": -1, "ExecutablePath": str(executable)},
               {"Name": "codelldb.exe", "ProcessId": -2},
               {"Name": "python.exe", "ProcessId": -3, "CommandLine": "python -m pytest some_test.py"}]
    refresh = [*initial, {"Name": "app.exe", "ProcessId": -4, "CommandLine": f'app --fixture="{late.parent}"'}]
    calls = iter([initial, refresh, refresh])
    monkeypatch.setattr(wa, "active_processes", lambda: next(calls))
    assert cli("purge", "--apply") == 0
    assert not idle.exists() and all(p.exists() for p in (executable, late, debug, var_test))
    assert capsys.readouterr().out.count("skipped: active process") == 4


@pytest.mark.skipif(os.name != "nt", reason="Windows directory delete-sharing")
def test_purge_preserves_slot_used_as_process_cwd(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    assert cli("slot", "in-use") == 0
    payload = purge_fixture(tmp_path, ".work/in-use/nested/payload")
    with subprocess.Popen([sys.executable, "-B", "-c", "import sys; print('ready', flush=True); sys.stdin.read()"],
                          cwd=payload.parent, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        try:
            assert child.stdout.readline().strip() == b"ready"
            assert cli("purge", "--slots", "--apply") == 0
            assert payload.is_file() and "busy directory" in capsys.readouterr().out
        finally:
            child.stdin.close()
            child.wait(timeout=5)


def test_purge_minimum_age_uses_job_receipt_and_keeps_tracked_content(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    scratch = purge_fixture(tmp_path, f"{wa.RUNS}/closed/scratch/fixture").parent
    receipt = scratch.parent / "result.json"
    receipt.write_text('{"job_closed": true}')
    os.utime(scratch, (1_000_000_000, 1_000_000_000))
    assert cli("purge", "--managed-scratch", "--min-age-hours", "1", "--apply") == 0
    assert scratch.exists() and "below minimum age" in capsys.readouterr().out
    os.utime(receipt, (1_000_000_000, 1_000_000_000))
    subprocess.run(["git", "init", "--quiet"], cwd=tmp_path, check=True)
    subprocess.run(["git", "add", "--", scratch.relative_to(tmp_path).as_posix()], cwd=tmp_path, check=True)
    assert cli("purge", "--managed-scratch", "--min-age-hours", "1", "--apply") == 0
    assert scratch.exists() and "tracked path" in capsys.readouterr().out


def test_closed_failure_and_conflicting_receipts_cannot_be_purged(tmp_path, purge_workspace, capsys):
    cli, _ = purge_workspace
    retained = []
    for key, status in (("a", "failed"), ("b", "incomplete"), ("c", "wrong_id"), ("d", "duplicate")):
        run_id = key * 32
        payload = purge_fixture(tmp_path, f"{wa.RUNS}/{run_id}/scratch/output")
        retained.append(payload)
        receipt = payload.parents[1] / "result.json"
        record = {"schema": 1, "run": run_id, "job_closed": True, "exit": 1 if status == "failed" else 0}
        if status == "wrong_id":
            record["run"] = "0" * 32
        if status == "incomplete":
            record.pop("exit")
        raw = json.dumps(record)
        if status == "duplicate":
            raw = '{"exit":1,' + raw[1:]
        receipt.write_text(raw)
    assert cli("purge", "--managed-scratch", "--apply") == 0
    output = capsys.readouterr().out
    assert "failed job requires review" in output and output.count("invalid managed job receipt") == 2
    assert "invalid ownership record" in output and all(path.exists() for path in retained)


def test_ownership_marker_hardlink_is_not_read_or_treated_as_clearance(tmp_path, purge_workspace, monkeypatch):
    cli, source = purge_workspace
    assert cli("slot", "sample") == 0
    marker = tmp_path / ".work/sample" / wa.SLOT_MARKER
    os.link(marker, tmp_path / "another-owner")
    policy_doc = json.loads(source.read_bytes())
    original = Path.open

    def deny_marker(path, *args, **kwargs):
        assert path != marker
        return original(path, *args, **kwargs)

    monkeypatch.setattr(Path, "open", deny_marker)
    rows = {row["path"]: row for row in wa.catalog(tmp_path, policy_doc, False) if "path" in row}
    assert rows[".work/sample"]["state"] == "invalid-slot/keep"
    assert cli("purge", "--slot-name", "sample", "--apply") == 1
    assert marker.is_file()


@pytest.mark.parametrize("location", ["ancestor", "target", "inside"])
def test_purge_rejects_links_without_following_them(tmp_path, purge_workspace, capsys, location):
    cli, _ = purge_workspace
    outside = purge_fixture(tmp_path, "unapproved/keep")
    candidate = tmp_path / ("target" if location == "ancestor" else "target/debug")
    if location == "inside":
        candidate.mkdir(parents=True)
        candidate /= "nested"
    else:
        candidate.parent.mkdir(exist_ok=True)
    if os.name == "nt":
        # Use native junction creation without requiring developer-mode symlink privileges.
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(candidate), str(outside.parent)],
                       check=True, capture_output=True)
    else:
        candidate.symlink_to(outside.parent, target_is_directory=True)
    assert cli("purge", "--debug-target", "--apply") == 0
    assert outside.is_file() and candidate.is_dir()
    assert "Skipped: 1" in capsys.readouterr().out


def test_purge_reports_permission_denial_and_continues(tmp_path, purge_workspace, monkeypatch, capsys):
    cli, _ = purge_workspace
    debug = purge_fixture(tmp_path, "target/debug/obj")
    other = purge_fixture(tmp_path, "var/test/fixture")
    original = wa.shutil.rmtree

    def rmtree(path, **kwargs):
        if path == debug.parent:
            kwargs["onerror"](os.unlink, debug, (PermissionError, PermissionError("access denied"), None))
        else:
            original(path, **kwargs)

    with monkeypatch.context() as patch:
        patch.setattr(wa.shutil, "rmtree", rmtree)
        assert cli("purge", "--apply") == 1
    assert debug.is_file() and not other.exists()
    assert "access denied" in capsys.readouterr().out


@pytest.fixture
def staging_archives(tmp_path):
    digest = lambda raw: hashlib.sha256(raw).hexdigest()
    parts = [b"first part", b"second part"]
    joined = b"".join(parts)
    descriptor = tmp_path / wa.SPECIAL_ARCHIVE_DESCRIPTOR
    descriptor.parent.mkdir(parents=True)
    manifest, build = "a" * 64, "b" * 64
    raw = json.dumps({"kind": "installer_whole_program_archive", "version": "0.1.8", "build_id": build,
        "manifest_sha256": manifest, "program": {"format": "7zip_split_zip", "name": "program.zip",
        "size_bytes": len(joined), "sha256": digest(joined), "parts": [
            {"name": f"program.zip.{i:03}", "size_bytes": len(part), "sha256": digest(part)}
            for i, part in enumerate(parts, 1)]}}).encode()
    descriptor.write_bytes(raw)
    for i, part in enumerate(parts, 1):
        (descriptor.parent / f"program.zip.{i:03}").write_bytes(part)
    cold = {"normal_exit": True, "cold_proved": True}
    receipt = json.dumps({"status": "UPGRADE_COMMITTED_SCOPED_READBACK", "source": "special",
        "no_external_provider_or_accounts": True, "seals": {"baseline_build": build, "baseline_manifest_sha256": manifest},
        "exit": {"baseline": cold, "upgraded": cold}, "shell_profiles": [{"cold_proved": True,
            "identifier": f"io.yichen.desktop.localtest.{i:016x}"} for i in (1, 2)]}).encode()
    rules = {"descriptor_sha256": digest(raw), "cold_fixture_receipts": {}}
    targets = []
    for name in ("r4u-s01", "r5u-s01"):
        scope = tmp_path / ".validation" / name
        path = scope / "w/o/archive-staging/assembled-program.zip"
        path.parent.mkdir(parents=True)
        path.write_bytes(joined)
        path.with_name("installer-program.json").write_bytes(raw)
        (scope / "e").mkdir()
        (scope / "e/receipt.json").write_bytes(receipt)
        (scope / "w/Data").mkdir()
        rules["cold_fixture_receipts"][name] = digest(receipt)
        targets.append(path)
    subprocess.run(["git", "init", "--quiet"], cwd=tmp_path, check=True)
    return tmp_path, {"reviewed_special_predecessor_staging": rules}, descriptor, targets


@pytest.mark.skipif(os.name != "nt", reason="exact pinned archive disposition requires Windows")
@pytest.mark.parametrize("mutation,reason", [(None, None), ("source", "retained split volume changed"),
                                             ("target", "hash differs"), ("tracked", "tracked artifact"),
                                             ("active-profile", "active process")])
def test_reviewed_archives_only_delete_verified_staging_copies(staging_archives, capsys, mutation, reason):
    root, rules, descriptor, targets = staging_archives
    source = descriptor.with_name("program.zip.002")
    if mutation in {"source", "target"}:
        path = source if mutation == "source" else targets[-1]
        path.write_bytes(b"x" * path.stat().st_size)
    if mutation == "tracked":
        subprocess.run(["git", "add", "--", targets[-1].relative_to(root).as_posix()], cwd=root, check=True)
    def processes():
        command = "io.yichen.desktop.localtest.0000000000000001" if mutation == "active-profile" else "unrelated"
        return [{"Name": "msedgewebview2.exe", "ProcessId": os.getpid() + 100_000, "CommandLine": command}]
    assert wa.clean_reviewed_upgrade_archives(root, rules, True, process_reader=processes) == int(reason is not None)
    summary = json.loads(capsys.readouterr().out.splitlines()[-1])
    assert all(path.exists() == bool(reason) for path in targets)
    assert all(path.with_name("installer-program.json").is_file() and (path.parents[2] / "Data").is_dir() for path in targets)
    assert source.is_file() and descriptor.is_file()
    if reason:
        assert reason in summary["issues"][0] and summary["logical_bytes_deleted"] == 0
    else:
        assert summary["logical_bytes_deleted"] > 0


@pytest.mark.skipif(os.name != "nt", reason="Windows filesystem stream and deletion checks")
@pytest.mark.parametrize("mutation,expected", [(None, None), ("alternate", "alternate stream"),
    ("changed-bytes", "hash differs"), ("extra-member", "inventory changed"), ("tracked", "tracked artifact")])
def test_detached_copy_only_retires_byte_identical_members_and_no_alternate_streams(tmp_path, monkeypatch, mutation, expected):
    source, target = tmp_path / "build/original", tmp_path / ".tmp/extraction"
    source.mkdir(parents=True)
    target.mkdir(parents=True)
    (tmp_path / ".validation").mkdir()
    (source / "payload.bin").write_bytes(b"ok")
    (source / "only-source.bin").write_bytes(b"unique source")
    (target / "payload.bin").write_bytes(b"no" if mutation == "changed-bytes" else b"ok")
    if mutation == "alternate":
        Path(str(target / "payload.bin") + ":extra").write_bytes(b"unique named stream")
    if mutation == "extra-member":
        (target / "unknown.bin").write_bytes(b"keep")
    subprocess.run(["git", "init", "--quiet"], cwd=tmp_path, check=True)
    if mutation == "tracked":
        subprocess.run(["git", "add", "--", ".tmp/extraction/payload.bin"], cwd=tmp_path, check=True)
    spec = detached.CopyPlan(detached.Copy("build/original", 2, 15), (detached.Copy(".tmp/extraction", 1, 2),))
    monkeypatch.setattr(detached, "PLANS", {"test": spec})
    idle = lambda: [{"Name": "python.exe", "ProcessId": os.getpid()}]
    result = detached.reclaim("test", True, root=tmp_path, process_reader=idle)
    assert (source / "payload.bin").read_bytes() == b"ok" and (source / "only-source.bin").is_file()
    if expected:
        assert result["status"] == "stopped/keep-remainder" and expected in result["error"], result
        assert target.is_dir() and (target / "payload.bin").is_file()
        if mutation == "alternate":
            assert Path(str(target / "payload.bin") + ":extra").read_bytes() == b"unique named stream"
    else:
        assert result["status"] == "completed" and not target.exists(), result
        assert result["targets"][0]["logical_bytes_deleted"] == 2
