"""Handoff evidence tests; never run YiChen or contact a real endpoint."""
from contextlib import contextmanager, nullcontext
import importlib
import os
from pathlib import Path, PureWindowsPath
import sys
from types import SimpleNamespace

import pytest


MS = 1_000_000


@pytest.fixture
def handoff(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    return importlib.import_module("release_online_handoff")


@pytest.fixture
def case():
    install = PureWindowsPath(r"I:\QA workspace\.work\ugproof-0123456789ab\i")
    source = install / ".r" / ("a" * 16) / "yichen.exe"
    helper = install.parent / ("yc-" + "b" * 12) / ("desktop-helper-" + "c" * 64) / "yichen-updater.exe"
    approved = ["update-online-desktop", str(install), "0.2.7", "d" * 64, "e" * 64, "upgrade"]
    owner = "f" * 64

    def process(pid, image, started, exited):
        return {"pid": pid, "image": str(image), "started_ns": started * MS, "exited_ns": exited * MS, "exit_code": 0}

    report = {"schema_version": 1, "mode": "online_desktop", "parent": process(10, install / "yichen.exe", 1001, 1003),
              "desktop": process(11, source, 1002, 1010), "helper": process(12, helper, 1008, 1020),
              "desktop_parent_pid": 10, "helper_parent_pid": 11, "desktop_bound_ns": 1004 * MS,
              "ready": {"pid": 11, "data_root": str(install / "data"), "identity_digest": owner,
                        "observed_ns": 1005 * MS, "phase": "normal_ready", "worker_mode": "normal",
                        "identity_epoch": 1, "worker_generation": 2},
              "preview_ns": 1012 * MS, "helper_bound_ns": 1013 * MS, "consent_release_ns": 1014 * MS,
              "checkpoint": {"test": "owned by the outer verifier"}, "helper_args": approved.copy(), "job_drained_ns": 1021 * MS}
    return report, (install, source, helper), {"owner": owner, "expected_args": approved, "published_ns": 1000 * MS,
                                               "committed_ms": 1016}


def test_exact_handoff_after_publication_before_commit(handoff, case):
    report, paths, options = case
    report["helper_args"][1] = "\\\\?\\" + report["helper_args"][1]
    # Exit can complete while the same updater is waiting at preview.
    report["desktop"]["exited_ns"] = report["helper_bound_ns"]
    assert handoff.verify_handoff(report, *paths, **options) is None


@pytest.mark.parametrize(("section", "field", "bad"), [
    (None, "mode", "cold_root"), (None, "schema_version", True), (None, "checkpoint", None),
    (None, "desktop_parent_pid", 12), (None, "helper_parent_pid", 10),
    ("parent", "image", r"I:\unrelated\yichen.exe"), ("helper", "pid", 11),
    ("helper", "image", r"I:\unrelated\yichen-updater.exe"), ("helper", "exit_code", 2),
    ("desktop", "exit_code", False), ("desktop", "exited_ns", 1007 * MS),
    ("ready", "pid", 12), ("ready", "identity_digest", "0" * 64),
    ("ready", "data_root", r"I:\unrelated\data"), ("ready", "identity_epoch", False),
    ("ready", "observed_ns", 1008 * MS), (None, "preview_ns", 1007 * MS),
    (None, "helper_bound_ns", 1011 * MS), (None, "consent_release_ns", 1012 * MS),
    (None, "job_drained_ns", 1019 * MS),
])
def test_rejects_crossed_process_trees_owner_or_lifetimes(handoff, case, section, field, bad):
    report, paths, options = case
    (report if section is None else report[section])[field] = bad
    with pytest.raises(ValueError, match=r"(online_handoff|native_owner)_unproved"):
        handoff.verify_handoff(report, *paths, **options)


@pytest.mark.parametrize(("index", "bad"), [(0, "update-online"), (1, r"I:\other"), (2, "0.2.8"),
                                           (3, "0" * 64), (4, "0" * 64), (5, "repair")])
def test_signed_offer_arguments_cannot_be_switched(handoff, case, index, bad):
    report, paths, options = case
    report["helper_args"][index] = bad
    with pytest.raises(ValueError, match=handoff.HANDOFF):
        handoff.verify_handoff(report, *paths, **options)


@pytest.mark.parametrize(("key", "bad"), [("published_ns", 1002 * MS), ("committed_ms", 1014), ("committed_ms", 1021)])
def test_rejects_replay_or_commit_not_proved_after_consent(handoff, case, key, bad):
    report, paths, options = case
    options[key] = bad
    with pytest.raises(ValueError, match=handoff.HANDOFF):
        handoff.verify_handoff(report, *paths, **options)


@pytest.mark.parametrize("argument", ["source", "helper"])
def test_even_matching_receipts_cannot_substitute_a_nonindependent_image(handoff, case, argument):
    report, (install, source, helper), options = case
    if argument == "source":
        source = install / "yichen.exe"
        report["desktop"]["image"] = str(source)
    else:
        helper = install / "runtime" / "yichen-updater.exe"
        report["helper"]["image"] = str(helper)
    with pytest.raises(ValueError, match=handoff.HANDOFF):
        handoff.verify_handoff(report, install, source, helper, **options)


@pytest.mark.parametrize("fault", [None, "bad_reply", "wrong_image", "early_preview", "wrong_offer", "extra_arg",
                                   "helper_exited_in_read", "failed_checkpoint", "helper_exited_in_checkpoint"])
def test_live_only_reads_bound_helper_and_releases_consent_after_checkpoint(handoff, case, monkeypatch, capsys, fault):
    report, (install, source, helper_image), options = case
    temporary = install.parent / "t-12345678"
    events = []
    observed_args = ["argv0 is not image evidence", *report["helper_args"]]
    observed_args[2] = "\\\\?\\" + observed_args[2]
    if fault == "wrong_offer":
        observed_args[5] = "withheld unrelated input"
    if fault == "extra_arg":
        observed_args.append("withheld unrelated input")

    class Proc:
        def __init__(self, section, ppid):
            self.section, self.ppid = section, ppid
            self.row = report[section]
            self.pid = self.row["pid"]

        def image(self):
            return r"I:\unrelated\updater.exe" if self.section == "helper" and fault == "wrong_image" else self.row["image"]

        def clock(self):
            if self.section == "helper" and fault == "early_preview":
                return report["preview_ns"] + MS, 0
            return self.row["started_ns"], 0

        def parent_pid(self):
            return self.ppid

        def alive(self):
            return not (self.section == "helper" and ((fault == "helper_exited_in_read" and "cmdline" in events)
                        or (fault == "helper_exited_in_checkpoint" and "checkpoint" in events)))

        def exited(self, image, seconds):
            assert image == self.row["image"] and seconds > 0
            events.append(f"exit:{self.section}")
            return self.row

    root, app, helper = Proc("parent", 0), Proc("desktop", 10), Proc("helper", 11)

    def cmdline():
        events.append("cmdline")
        return observed_args

    def process(pid):
        assert pid == helper.pid and events[-1] == "exit:desktop"
        return SimpleNamespace(cmdline=cmdline)

    @contextmanager
    def desktop(expected, *, parent=None):
        if parent is None:
            assert expected == source
            yield app, app.row["image"]
        else:
            assert expected == helper_image and parent is app and events[-1] == "native"
            yield helper, helper.row["image"]

    def drain(seconds):
        assert seconds > 0 and events[-1] == "exit:helper"
        events.append("drain")
        return report["job_drained_ns"]

    @contextmanager
    def launch(image, cwd, env):
        assert image == install / "yichen.exe" and cwd == install and env == {"TEMP": str(temporary)}
        events.append("launch")
        yield SimpleNamespace(root=root, root_image=root.row["image"], desktop=desktop, drain=drain)

    def bridge(*_):
        assert events[-1] == "exit:parent"
        events.append("native")
        return report["ready"]

    def checkpoint():
        assert events[-1] == "cmdline"
        assert "may now explicitly confirm" not in capsys.readouterr().out
        events.append("checkpoint")
        if fault == "failed_checkpoint":
            raise ValueError(handoff.HANDOFF)
        return report["checkpoint"]

    replies = iter(("READY", "SKIP" if fault == "bad_reply" else "PREVIEW"))
    ticks = iter(report[stage] for stage in ("desktop_bound_ns", "preview_ns", "helper_bound_ns", "consent_release_ns"))
    endpoint = nullcontext((install / "data" / "endpoint.json", {"written": 123}))
    live = SimpleNamespace(installation=install, cold_writer=nullcontext, pin_bridge_endpoint=lambda: endpoint)
    monkeypatch.setattr(handoff, "launch_private_job", launch)
    monkeypatch.setattr(handoff, "time", SimpleNamespace(time_ns=lambda: next(ticks)))
    monkeypatch.setattr(handoff, "input", lambda _: next(replies), raising=False)
    monkeypatch.setattr(sys, "stdin", SimpleNamespace(isatty=lambda: True))
    monkeypatch.setitem(sys.modules, "psutil", SimpleNamespace(Process=process, Error=RuntimeError))
    monkeypatch.setattr(handoff, "import_module", lambda _: SimpleNamespace(
        _observe_ready=bridge, _isolated_environment=lambda *_: {"TEMP": str(temporary)}))

    def run():
        return handoff.observe_handoff(live, install, source, helper_image, temporary=temporary, person="1" * 64,
                                       owner=options["owner"], expected_args=options["expected_args"], checkpoint=checkpoint)

    if fault is None:
        actual = run()
        assert actual == report and actual["checkpoint"] is report["checkpoint"]
        assert events == ["launch", "exit:parent", "native", "exit:desktop", "cmdline", "checkpoint", "exit:helper", "drain"]
        assert "may now explicitly confirm" in capsys.readouterr().out
    else:
        with pytest.raises(ValueError, match=handoff.HANDOFF):
            run()
        output = capsys.readouterr().out
        assert "STOP:" in output and "may now explicitly confirm" not in output and "withheld unrelated input" not in output
        assert "drain" not in events
        assert events.count("cmdline") == int(fault not in {"bad_reply", "wrong_image", "early_preview"})
        assert events.count("checkpoint") == int(fault in {"failed_checkpoint", "helper_exited_in_checkpoint"})


@pytest.mark.skipif(os.name != "nt", reason="Windows Job and process handles")
def test_native_job_binds_direct_helper_after_retained_desktop_exits(handoff, tmp_path):
    psutil = pytest.importorskip("psutil")
    image = Path(sys._base_executable).resolve(strict=True)
    proceed = tmp_path / "spawn"
    finish = tmp_path / "done"
    wait = """import pathlib, time
def wait_for(name):
    deadline = time.monotonic() + 20
    while not pathlib.Path(name).exists():
        if time.monotonic() >= deadline:
            raise SystemExit(5)
        time.sleep(0.02)
"""
    # Both children are inert Python processes with ordinary lifetime and exit
    # status. The helper's script name gives Python the real six-argument shape.
    (tmp_path / "update-online-desktop").write_text(wait + "wait_for('done')\n", encoding="ascii")
    helper_args = ["update-online-desktop", str(tmp_path / "isolated fixture"), "0.2.7", "a" * 64, "b" * 64, "upgrade"]
    spawn = "import subprocess, sys; subprocess.Popen([sys.executable, *sys.argv[1:]])"
    desktop_code = wait + "wait_for('spawn')\n" + spawn
    try:
        with handoff.launch_private_job(image, tmp_path, os.environ,
                                        arguments=["-I", "-B", "-c", spawn, "-I", "-B", "-c", desktop_code, *helper_args]) as job:
            root = job.root.exited(job.root_image, 8)
            with job.desktop(image) as (app, desktop_image):
                assert app.parent_pid() == root["pid"]
                with pytest.raises(ValueError, match="root_launch_unproved"):
                    with job.desktop(image, parent=SimpleNamespace(pid=app.pid)):
                        pytest.fail("an unbound PID is not a parent")
                proceed.touch()
                desktop = app.exited(desktop_image, 8)
                with pytest.raises(ValueError, match="root_launch_unproved"):
                    with job.desktop(image):
                        pytest.fail("a helper is not the root launcher child")
                with job.desktop(image, parent=app) as (helper, helper_image):
                    assert desktop["started_ns"] <= helper.clock()[0] <= desktop["exited_ns"]
                    handoff._inspect_helper(helper, image, app.pid, helper_args, psutil)
                    finish.touch()
                    exited = helper.exited(helper_image, 8)
            with pytest.raises(ValueError, match="root_launch_unproved"):
                with job.desktop(image, parent=app):
                    pytest.fail("the parent handle is no longer retained")
            assert job.drain(8) >= exited["exited_ns"]
    finally:
        proceed.touch(exist_ok=True)
        finish.touch(exist_ok=True)
