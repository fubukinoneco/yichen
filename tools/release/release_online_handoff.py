"""Observe the desktop's real upgrade handoff without granting product consent."""
from __future__ import annotations

from importlib import import_module
import os
from pathlib import PureWindowsPath
import re
import sys
import time

from release_provenance import need
from release_setup_launch import (NATIVE_READY, _pid, _positive, _zero, launch_private_job,
                                  same_path, verify_ready)
from release_setup_live import ordinary_name


HANDOFF = "release.rolling_upgrade_online_handoff_unproved"
MODE = "online_desktop"
_NS_PER_MS = 1_000_000


def _sha(value):
    return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None


def _plain_path(value):
    path = PureWindowsPath(value)
    need(path.is_absolute() and re.fullmatch(r"[A-Za-z]:", path.drive)
         and all(ordinary_name(part) for part in path.parts[1:]), HANDOFF)
    return path


def _approved_arguments(install, source_image, helper_image, expected, owner):
    root, source, helper = map(_plain_path, (install, source_image, helper_image))
    need(source == root / ".r" / source.parent.name / "yichen.exe"
         and re.fullmatch(r"[0-9a-f]{16}", source.parent.name)
         and helper.parent.parent.parent == root.parent and helper.name == "yichen-updater.exe"
         and re.fullmatch(r"desktop-helper-[0-9a-f]{64}", helper.parent.name)
         and re.fullmatch(r"yc-[0-9a-f]{12}", helper.parent.parent.name) and _sha(owner), HANDOFF)
    need(isinstance(expected, (list, tuple)) and len(expected) == 6
         and expected[0] == "update-online-desktop" and same_path(expected[1], install)
         and isinstance(expected[2], str) and re.fullmatch(r"[0-9A-Za-z.+-]{1,128}", expected[2])
         and _sha(expected[3]) and _sha(expected[4]) and expected[5] == "upgrade", HANDOFF)
    return [expected[0], str(install), *expected[2:]]


def _matches_arguments(observed, approved):
    return (isinstance(observed, list) and len(observed) == 6 and observed[0] == approved[0]
            and same_path(observed[1], approved[1]) and observed[2:] == approved[2:])


def _require_helper(helper, image, parent_pid):
    need(helper.alive() and helper.parent_pid() == parent_pid and same_path(helper.image(), image), HANDOFF)


def _inspect_helper(helper, image, parent_pid, approved, psutil):
    _require_helper(helper, image, parent_pid)
    try:
        observed = psutil.Process(helper.pid).cmdline()
    except (psutil.Error, OSError, UnicodeError):
        raise ValueError(HANDOFF) from None
    _require_helper(helper, image, parent_pid)
    # The retained native handle proves the image, not argv[0]. Never return
    # anything read from a mismatched command line or any process environment.
    need(isinstance(observed, list) and len(observed) == 7 and _matches_arguments(observed[1:], approved), HANDOFF)


def observe_handoff(live, install, source_image, helper_image, *, temporary, person, owner, expected_args, checkpoint):
    """Supervise the approved installation; the caller owns input pins and state evidence."""
    approved = _approved_arguments(install, source_image, helper_image, expected_args, owner)
    need(sys.stdin.isatty() and _sha(person) and callable(checkpoint)
         and live.installation == install and temporary.parent == install.parent
         and re.fullmatch(r"t-[0-9a-f]{8}", temporary.name), HANDOFF)
    try:
        import psutil
    except ImportError:
        raise ValueError("release.rolling_upgrade_online_process_reader_missing") from None

    collector = import_module("collect-setup-rehearsal")
    environment = collector._isolated_environment(os.environ, install, temporary)
    root_image = install / "yichen.exe"
    with live.cold_writer():
        try:
            with live.pin_bridge_endpoint() as (_, prior_endpoint):
                pass
        except FileNotFoundError:
            prior_endpoint = None
    try:
        with launch_private_job(root_image, install, environment) as launch:
            parent = launch.root.exited(launch.root_image, 90)
            _verify_process(parent, root_image)
            with launch.desktop(source_image) as (app, desktop_image):
                desktop_started, _ = app.clock()
                desktop_bound_ns = time.time_ns()
                desktop_parent_pid = app.parent_pid()
                need(parent["started_ns"] <= desktop_started <= parent["exited_ns"] <= desktop_bound_ns
                     and desktop_parent_pid == parent["pid"] != app.pid, HANDOFF)
                print(f"Original desktop PID {app.pid} bound to this isolated root. Use the approved account.", flush=True)
                need(input("When the normal account is ready, enter READY: ").strip() == "READY", NATIVE_READY)
                ready = collector._observe_ready(live, install, app, desktop_started, prior_endpoint, person, owner, environment)
                need(desktop_bound_ns <= ready["observed_ns"], HANDOFF)
                print("Native identity verified. Start the approved upgrade from this desktop's version settings. "
                      "Allow the original desktop to exit through its own prompt. Wait for the independent "
                      "updater's '\u786e\u8ba4\u5347\u7ea7\u7a0b\u5e8f' screen. Do not confirm program replacement yet.", flush=True)
                need(input("At that exact confirmation screen, enter PREVIEW: ").strip() == "PREVIEW", HANDOFF)
                preview_ns = time.time_ns()
                # The original desktop may already have exited. Its retained
                # handle and lifetimes still bind the direct helper parent.
                with launch.desktop(helper_image, parent=app) as (helper, active_helper_image):
                    helper_started, _ = helper.clock()
                    helper_parent_pid = helper.parent_pid()
                    need(len({parent["pid"], app.pid, helper.pid}) == 3 and helper_parent_pid == app.pid
                         and ready["observed_ns"] < helper_started <= preview_ns, HANDOFF)
                    desktop = app.exited(desktop_image, 90)
                    _verify_process(desktop, source_image)
                    need(desktop["started_ns"] == desktop_started and helper_started <= desktop["exited_ns"], HANDOFF)
                    _inspect_helper(helper, helper_image, app.pid, approved, psutil)
                    helper_bound_ns = time.time_ns()
                    need(max(desktop["exited_ns"], preview_ns) <= helper_bound_ns, HANDOFF)
                    before = checkpoint()
                    need(isinstance(before, dict), HANDOFF)
                    _require_helper(helper, helper_image, app.pid)
                    consent_release_ns = time.time_ns()
                    need(helper_bound_ns <= consent_release_ns, HANDOFF)
                    print("The same updater and pre-consent state are verified. You may now explicitly confirm the "
                          "upgrade there. When it finishes, close the updater with its top-right X; do not use "
                          "Restart YiChen or open the desktop yourself.", flush=True)
                    helper_exit = helper.exited(active_helper_image, 1800)
                    need(helper_exit["started_ns"] == helper_started
                         and consent_release_ns < helper_exit["exited_ns"], HANDOFF)
            drained = launch.drain(60)
            need(helper_exit["exited_ns"] <= drained, HANDOFF)
    except (Exception, KeyboardInterrupt):
        print("STOP: no handoff receipt. Do not consent or restart. If the updater is still awaiting consent, "
              "cancel there. Preserve the case and let the isolated processes exit normally.", flush=True)
        raise
    return {"schema_version": 1, "mode": MODE, "parent": parent, "desktop": desktop, "helper": helper_exit,
            "desktop_parent_pid": desktop_parent_pid, "helper_parent_pid": helper_parent_pid, "ready": ready,
            "desktop_bound_ns": desktop_bound_ns, "helper_bound_ns": helper_bound_ns, "helper_args": approved,
            "preview_ns": preview_ns, "consent_release_ns": consent_release_ns, "checkpoint": before,
            "job_drained_ns": drained}


def _verify_process(row, image):
    need(isinstance(row, dict) and set(row) == {"pid", "image", "started_ns", "exited_ns", "exit_code"}
         and _pid(row["pid"]) and same_path(row["image"], image) and _zero(row["exit_code"])
         and _positive(row["started_ns"]) and _positive(row["exited_ns"]) and row["started_ns"] < row["exited_ns"], HANDOFF)


def verify_handoff(report, install, source_image, helper_image, *, owner, expected_args, published_ns, committed_ms):
    """Check the receipt against the caller's independent offer, publication and commit evidence."""
    approved = _approved_arguments(install, source_image, helper_image, expected_args, owner)
    need(isinstance(report, dict) and set(report) == {"schema_version", "mode", "parent", "desktop", "helper",
         "desktop_parent_pid", "helper_parent_pid", "ready", "desktop_bound_ns", "helper_bound_ns", "helper_args",
         "preview_ns", "consent_release_ns", "checkpoint", "job_drained_ns"}
         and type(report["schema_version"]) is int and report["schema_version"] == 1 and report["mode"] == MODE
         and isinstance(report["checkpoint"], dict) and _matches_arguments(report["helper_args"], approved), HANDOFF)
    parent, desktop, helper = (report[name] for name in ("parent", "desktop", "helper"))
    for row, image in ((parent, install / "yichen.exe"), (desktop, source_image), (helper, helper_image)):
        _verify_process(row, image)
    need(len({parent["pid"], desktop["pid"], helper["pid"]}) == 3
         and _pid(report["desktop_parent_pid"]) and report["desktop_parent_pid"] == parent["pid"]
         and _pid(report["helper_parent_pid"]) and report["helper_parent_pid"] == desktop["pid"], HANDOFF)
    verify_ready(report["ready"], pid=desktop["pid"], data_root=install / "data", owner_digest=owner)
    ready_ns = report["ready"]["observed_ns"]
    times = [published_ns, parent["started_ns"], desktop["started_ns"], parent["exited_ns"], report["desktop_bound_ns"],
             ready_ns, helper["started_ns"], report["preview_ns"], report["helper_bound_ns"], report["consent_release_ns"],
             helper["exited_ns"], report["job_drained_ns"]]
    # Same-millisecond commit cannot establish that it followed the go-ahead.
    need(all(_positive(value) for value in times) and times == sorted(times)
         and ready_ns < helper["started_ns"] <= desktop["exited_ns"] <= report["helper_bound_ns"]
         and report["consent_release_ns"] < helper["exited_ns"] and report["job_drained_ns"] <= time.time_ns()
         and _positive(committed_ms)
         and report["consent_release_ns"] // _NS_PER_MS < committed_ms <= helper["exited_ns"] // _NS_PER_MS, HANDOFF)
