"""Synthetic process and receipt checks; never start YiChen or contact an endpoint."""
from __future__ import annotations

from contextlib import contextmanager
import hashlib
import importlib
import json
import os
from pathlib import Path, PureWindowsPath
import subprocess
import sys
from types import SimpleNamespace

import pytest


@pytest.fixture
def launch_module(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    return importlib.import_module("release_setup_launch")


@pytest.fixture
def collector(launch_module):
    return importlib.import_module("collect-setup-rehearsal")


@pytest.fixture
def proofs():
    install = PureWindowsPath(r"I:\yichen\.work\ugproof-0123456789ab\i")
    args = {"installation": install, "desktop_image": install / ".r" / ("a" * 16) / "yichen.exe",
            "roots": {"installation": {"id": 12}, "data": {"id": 34}},
            "root_pin": {"stamp": {"id": 56}, "sha256": "3" * 64}, "root_manifest_sha256": "4" * 64,
            "activation_sha256": "5" * 64, "setup_exit": {"pid": 11, "exit_code": 0, "exited_ns": 10},
            "setup_exit_sha256": "6" * 64, "owner_digest": "7" * 64, "prior_pid": 10}

    def receipt(root_pid, child_pid, n):
        return {"schema_version": 2, "pid": child_pid, "image": str(args["desktop_image"]),
                "installation": str(install), "started_ns": n + 1, "exited_ns": n + 5, "exit_code": 0,
                "root_launch": {"mode": "cold_root", "setup_exit_sha256": args["setup_exit_sha256"],
                                "activation_sha256": args["activation_sha256"], "roots": args["roots"].copy(),
                                "root_image_pin": args["root_pin"].copy(), "root_manifest_sha256": args["root_manifest_sha256"],
                                "parent": {"pid": root_pid, "image": str(install / "yichen.exe"), "started_ns": n,
                                           "exited_ns": n + 2, "exit_code": 0},
                                "child_parent_pid": root_pid, "bound_ns": n + 3, "job_drained_ns": n + 6,
                                "ready": {"pid": child_pid, "data_root": str(install / "data"), "observed_ns": n + 4,
                                          "identity_digest": args["owner_digest"], "phase": "normal_ready",
                                          "worker_mode": "normal", "identity_epoch": 1, "worker_generation": 2}}}

    return receipt(12, 13, 20), receipt(14, 15, 30), args


def test_exact_two_root_launches_after_success(proofs, launch_module):
    write, reopen, args = proofs
    launch_module.verify_root_launch(write, reopen, **args)


@pytest.mark.parametrize(("section", "field", "value"), [
    ("", "schema_version", 1), ("", "root_launch", None), ("", "image", r"C:\foreign\yichen.exe"),
    ("", "pid", 13), ("", "pid", 11), ("", "exit_code", False),
    ("root_launch", "mode", "setup_resume"), ("root_launch", "setup_exit_sha256", "0" * 64),
    ("root_launch", "activation_sha256", "0" * 64), ("root_launch", "root_manifest_sha256", "0" * 64),
    ("root_launch", "roots", {}), ("root_launch", "root_image_pin", {}), ("root_launch", "child_parent_pid", 2000),
    ("root_launch", "bound_ns", 32 - 1), ("root_launch", "job_drained_ns", 33),
    ("parent", "pid", 12), ("parent", "image", r"C:\foreign\yichen.exe"), ("parent", "started_ns", 9),
    ("parent", "started_ns", 25), ("parent", "exited_ns", 30), ("parent", "exit_code", 1),
    ("ready", "pid", 14), ("ready", "data_root", r"C:\foreign\data"), ("ready", "phase", "repair_ready"),
    ("ready", "identity_digest", "8" * 64), ("ready", "identity_epoch", True),
    ("ready", "worker_generation", None), ("ready", "observed_ns", 35),
])
def test_root_launch_rejects_unbound_or_replayed_evidence(proofs, launch_module, section, field, value):
    write, reopen, args = proofs
    modified = reopen if not section else reopen["root_launch"]
    if section in {"parent", "ready"}:
        modified = modified[section]
    modified[field] = value
    match = "native_owner_unproved" if section == "ready" and field != "observed_ns" else "root_launch_unproved"
    with pytest.raises(ValueError, match=match):
        launch_module.verify_root_launch(write, reopen, **args)


def test_active_slot_image_never_counts_as_the_root_launcher(proofs, launch_module):
    write, reopen, args = proofs
    reopen["root_launch"]["parent"]["image"] = reopen["image"]
    with pytest.raises(ValueError, match=launch_module.ROOT_LAUNCH):
        launch_module.verify_root_launch(write, reopen, **args)


def test_readiness_uses_same_native_pid_and_projects_no_secrets(proofs, launch_module):
    write, _, args = proofs
    expected = write["root_launch"]["ready"]
    status = {"schema_version": 1, "pid": write["pid"], "data_root": str(args["installation"] / "data"),
              "unrelated": "not exported"}
    runtime = {**expected, "person_id": "approved synthetic identity", "token": "not exported"}
    assert launch_module.project_ready(status, runtime, write["pid"], args["installation"] / "data",
                                       runtime["person_id"], args["owner_digest"], 24) == expected
    with pytest.raises(ValueError, match=launch_module.NATIVE_READY):
        launch_module.project_ready(status, runtime, write["pid"], args["installation"] / "data",
                                    "different synthetic identity", args["owner_digest"], 24)


@pytest.mark.parametrize("fault", [None, "stale_endpoint", "old_stamp", "wrong_pid", "wrong_data", "missing_route", "wrong_person", "exited"])
def test_only_fresh_scoped_bridge_authorizes_readiness(collector, fault, tmp_path, monkeypatch):
    app = SimpleNamespace(pid=148, alive=lambda: not (fault == "exited" and len(calls) == 3))
    stamp = {"written": 116444736000000000 if fault == "old_stamp" else 116444736000000005}
    data = tmp_path / "data"
    person = "explicit QA identity"
    calls = []

    @contextmanager
    def endpoint():
        yield data / "system/agent-bridge/endpoint.json", stamp

    def read(endpoint, operation, install, environment):
        assert endpoint == data / "system/agent-bridge/endpoint.json"
        assert install == tmp_path
        calls.append(operation)
        return {"status": {"schema_version": 1, "pid": 149 if fault == "wrong_pid" else app.pid,
                           "data_root": str(data / "wrong" if fault == "wrong_data" else data)},
                "control": {"endpoints": [{"method": "GET", "path": collector.RUNTIME_ROUTE}]
                            if fault != "missing_route" else []},
                "beichen-runtime-status": {"phase": "normal_ready", "worker_mode": "normal",
                                           "person_id": "wrong" if fault == "wrong_person" else person,
                                           "identity_epoch": 2, "worker_generation": 3, "token": "discarded"}}[operation]

    monkeypatch.setattr(collector, "_bridge_read", read)
    prior = stamp.copy() if fault == "stale_endpoint" else None

    def inspect():
        return collector._observe_ready(SimpleNamespace(pin_bridge_endpoint=endpoint), tmp_path, app, 100, prior,
                                        person, "a" * 64, {})

    if fault is None:
        assert inspect()["identity_digest"] == "a" * 64
        assert calls == ["status", "control", "beichen-runtime-status"]
    else:
        with pytest.raises(ValueError, match="(native_owner|root_launch)_unproved"):
            inspect()
        assert len(calls) == {"stale_endpoint": 0, "old_stamp": 0, "wrong_pid": 1, "wrong_data": 1, "missing_route": 2,
                              "wrong_person": 3, "exited": 3}[fault]


def test_local_profile_does_not_inherit_caller_overrides(collector, tmp_path):
    parent = {"SystemRoot": "C:\\Windows", "Yichen_Data_Root": "wrong", "YICHEN_DEV_AUTH": "wrong",
              "YICHEN_TEMPORARY_AUTH_ENABLED": "wrong", "YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER": "wrong",
              "WebView2_USER_DATA_FOLDER": "wrong", "PYTHONPATH": "wrong", "HTTPS_PROXY": "wrong", "MODEL_API_KEY": "wrong"}
    env = collector._isolated_environment(parent, tmp_path / "i", tmp_path / "t")
    assert set(env) == {"SystemRoot", "TEMP", "TMP", "YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER"}
    assert env["TEMP"] == env["TMP"] == str(tmp_path / "t")
    assert env["YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER"].startswith("io.yichen.desktop.localtest.")
    assert env != collector._isolated_environment(parent, tmp_path / "another" / "i", tmp_path / "t")


@pytest.mark.parametrize("extra", [[], ["--confirm-isolated-launch", "--pid", "100"]])
def test_desktop_preflight_is_explicit_and_never_accepts_an_external_pid(collector, monkeypatch, extra):
    command = ["collect-setup-rehearsal.py", "desktop", "--installation", "i", "--temporary", "t",
               "--setup-exit", "setup-exit.json", "--probe", "probe.json", "--output", "output.json",
               "--setup-exit-sha256", "0" * 64, "--root-manifest-sha256", "0" * 64, "--target-manifest-sha256", "0" * 64]
    monkeypatch.setattr(collector.sys, "argv", [*command, *extra])
    monkeypatch.setattr(collector, "observe_desktop", lambda *_: pytest.fail("unapproved launch"))
    with pytest.raises(SystemExit) as error:
        collector.main()
    assert error.value.code == 2


@pytest.mark.parametrize(("member", "observed", "resume", "calls"), [
    (True, "right", 1, ["query", "resume"]),
    (False, "right", 1, ["discard", "wait"]),
    (True, "wrong", 1, ["query", "discard", "wait"]),
    (True, "right", 0xffffffff, ["query", "resume", "discard", "wait"]),
    (True, "right", 2, ["query", "resume", "discard", "wait"]),
    (True, "right", 0, ["query", "resume"]),  # Uncertain state: never dispose a possibly running image.
])
def test_start_barrier_disposes_only_the_own_unstarted_handle(launch_module, monkeypatch, member, observed, resume, calls):
    tracked = []

    def record(action, result):
        def perform(handle, *_):
            assert handle == ("thread" if action == "resume" else "process")
            tracked.append(action)
            return result
        return perform

    def is_in_job(handle, job, found):
        assert handle == "process" and job == "job"
        found._obj.value = int(member)
        return 1

    def image(process):
        return record("query", observed)(process.handle)

    monkeypatch.setattr(launch_module._Process, "image", image)
    api = SimpleNamespace(is_in_job=is_in_job, resume=record("resume", resume),
                          discard_unstarted=record("discard", True), wait=record("wait", 0))
    info = SimpleNamespace(process="process", thread="thread", pid=10)
    if member and observed == "right" and resume == 1:
        assert launch_module._resume_bound_root(api, "job", info, "right")[1] == "right"
    else:
        with pytest.raises(ValueError, match=launch_module.ROOT_LAUNCH):
            launch_module._resume_bound_root(api, "job", info, "right")
    assert tracked == calls


@pytest.mark.skipif(os.name != "nt", reason="Windows isolation paths")
@pytest.mark.parametrize("fault", [None, "other_roots", "wrong_result", "stale_commit"])
def test_bound_wrapper_exit_must_be_the_same_committed_setup(collector, tmp_path, monkeypatch, fault):
    monkeypatch.setattr(collector, "ROOT", tmp_path)
    installation = tmp_path / ".work/ugproof-0123456789ab/i"
    evidence = tmp_path / ".validation/run/setup"
    evidence.mkdir(parents=True)
    setup_exit = evidence / "setup-exit.json"
    roots, sample = {"data": {"id": 1}}, {"file": {"id": 2}}
    active, session = "a" * 64, "b" * 64
    selector = {"session_id": session, "active_build_id": active}
    result = {"schema_version": 1, "outcome": "committed", "phase": collector.gate.COMMITTED,
              "session_id": "d" * 64 if fault == "wrong_result" else session,
              "active_build_id": active, "candidate_build_id": active}
    (evidence / "result.json").write_text(json.dumps(result), encoding="utf-8")
    record = {"schema_version": 3, "mode": "bound_update", "exit_code": 0, "roots": roots if fault != "other_roots" else {},
              "installation": str(installation), "pid": 21, "started_ns": 1_000_000_000, "exited_ns": 2_000_000_000,
              "collector_sha256": "c" * 64, "source_manifest_sha256": "d" * 64,
              "resource_sample": sample, "resource_sample_after": sample}
    setup_exit.write_text(json.dumps(record), encoding="utf-8")
    args = SimpleNamespace(setup_exit=setup_exit, setup_exit_sha256=hashlib.sha256(setup_exit.read_bytes()).hexdigest(),
                           target_manifest_sha256="e" * 64)
    queries = []

    def file(path, **options):
        assert path.parent == installation / ".yu" / f"u-{session}"
        queries.append(path.name)
        if path.name == "installer-result.json":
            assert options["expected_sha"] == hashlib.sha256((evidence / "result.json").read_bytes()).hexdigest()
            return None
        assert path.name == collector.gate.JOURNAL and options["capture"]
        journal = {"schema_version": 3, "phase": collector.gate.COMMITTED, "activation": {"candidate": selector},
                   "updated_at_ms": 999 if fault == "stale_commit" else 1500,
                   "recovery_point": {"previous_manifest_sha256": "d" * 64, "candidate_manifest_sha256": "e" * 64}}
        return json.dumps(journal).encode()

    def check():
        return collector._bound_setup_exit(args, SimpleNamespace(file=file), installation, roots, "c" * 64, sample, selector)

    if fault is None:
        assert check() == record
        assert queries == ["installer-result.json", collector.gate.JOURNAL]
    else:
        with pytest.raises(ValueError, match=collector.ROOT_LAUNCH):
            check()
        assert len(queries) == (2 if fault == "stale_commit" else 0)


@pytest.mark.skipif(os.name != "nt", reason="Windows NTFS writer lease sharing")
def test_cold_writer_probe_neither_ignores_a_warm_writer_nor_creates_the_lock(collector, tmp_path):
    installation = tmp_path / ".work/ugproof-0123456789ab/i"
    lock = installation / "data/system/data-root-writer.lock"
    lock.parent.mkdir(parents=True)
    live = collector.ReadOnlySetup(tmp_path, installation)
    with pytest.raises(FileNotFoundError):
        with live.cold_writer():
            pytest.fail("a missing writer lock is not a cold observation")
    assert not lock.exists()
    lock.touch()
    from ctypes import wintypes
    handle = live.api.CreateFileW(str(lock), 0xc0000000, 0, None, 3, 0, None)
    assert handle != wintypes.HANDLE(-1).value
    try:
        with pytest.raises(OSError) as held:
            with live.cold_writer():
                pytest.fail("the original writer still has the native lease")
        assert held.value.winerror == 32
    finally:
        live.api.CloseHandle(handle)
    with live.cold_writer():
        assert lock.stat().st_size == 0


@pytest.mark.skipif(os.name != "nt", reason="Windows private Job and native process handles")
@pytest.mark.parametrize("forward", [True, False])
def test_native_job_observes_only_its_direct_child_after_root_has_exited(launch_module, tmp_path, forward):
    # The outside process has the same image as the child. Only the two processes
    # started in this test ever run, and both finish by observing this temporary flag.
    image = Path(sys._base_executable).resolve(strict=True)
    flag = tmp_path / "done"
    wait_code = """import pathlib, sys, time
done = pathlib.Path(sys.argv[1])
deadline = time.monotonic() + 30
while not done.exists() and time.monotonic() < deadline:
    time.sleep(0.05)
sys.exit(0 if done.exists() else 9)
"""
    wait_args = ["-I", "-B", "-c", wait_code, str(flag)]
    outsider = subprocess.Popen([str(image), *wait_args], cwd=tmp_path, creationflags=subprocess.CREATE_NO_WINDOW)
    try:
        forward_code = "import subprocess, sys; subprocess.Popen([sys.executable, *sys.argv[1:]])" if forward else "pass"
        with launch_module.launch_private_job(image, tmp_path, os.environ,
                                              arguments=["-I", "-B", "-c", forward_code, *wait_args]) as scoped:
            root = scoped.root.exited(scoped.root_image, 8)
            assert launch_module.same_path(root["image"], image)
            assert outsider.poll() is None
            if forward:
                with pytest.raises(ValueError, match=launch_module.ROOT_LAUNCH):
                    with scoped.desktop(tmp_path / "foreign.exe"):
                        pytest.fail("bound a different image")
                with scoped.desktop(image) as (app, active_image):
                    assert app.pid != outsider.pid and app.parent_pid() == root["pid"]
                    assert root["started_ns"] <= app.clock()[0] <= root["exited_ns"]
                    flag.touch()
                    assert app.exited(active_image, 8)["exit_code"] == 0
            else:
                with pytest.raises(ValueError, match=launch_module.ROOT_LAUNCH):
                    with scoped.desktop(image):
                        pytest.fail("selected the non-member of our job")
            scoped.drain(8)
    finally:
        flag.touch(exist_ok=True)
        assert outsider.wait(8) == 0
