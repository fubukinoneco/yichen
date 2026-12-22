"""Collect observations for a separately approved, isolated interactive Setup rehearsal."""
from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import time

from release_provenance import need, scoped
import release_rolling_upgrade as gate
from release_setup_launch import (NATIVE_READY, ROOT_LAUNCH, ROOT_MODE, filetime_ns,
                                  launch_private_job, project_ready, same_path)
from release_setup_live import ReadOnlySetup, isolated_path, ordinary_name
from release_source_inputs import ROOT, digest_file, plain, write_new_json


BRIDGE_CLIENT = Path("core/beichen_hub/tools/agent_control/bridge_client.py")
RUNTIME_ROUTE = "/api/agent/v1/beichen/runtime-status"


def _write(path, value):
    write_new_json(path, value)


def _evidence_path(path):
    area = ROOT / ".validation"
    need(path.is_absolute() and path.is_relative_to(area) and len(path.relative_to(area).parts) >= 2
         and all(ordinary_name(name) and name.casefold() not in {"data", "resource-data"}
                 for name in path.relative_to(area).parts), gate.REFUSAL)
    return scoped(path, ROOT, (".validation",))


def _read_diagnostic(path):
    # The installer holds a write handle with read sharing. The Python reader
    # does not exclude that writer. Compare the prefix again after observing.
    plain(path)
    with path.open("rb") as stream:
        return stream.read(gate.DIAGNOSTIC_LIMIT + 1)


def observe_setup(args):
    install = isolated_path(ROOT, args.installation)
    live = ReadOnlySetup(ROOT, install)
    need(args.setup.is_absolute() and args.setup.is_relative_to(ROOT / "build"), gate.REFUSAL)
    setup = scoped(args.setup, ROOT, ("build",))
    evidence = _evidence_path(args.evidence)
    temporary = args.temporary
    need(temporary.parent == install.parent and re.fullmatch(r"t-[0-9a-f]{8}", temporary.name), gate.REFUSAL)
    need(gate.is_sha(args.source_manifest_sha256) and gate.is_sha(args.setup_sha256)
         and setup.suffix.lower() == ".exe", gate.REFUSAL)
    with live.pin_update_roots() as roots, live.pin_image(setup, setup=True) as image_stamp:
        need(digest_file(setup) == args.setup_sha256, "release.rolling_upgrade_setup_process_unproved")
        resource, source = _preflight_source(live, install, args.source_manifest_sha256, args.full_slots)
        before_sha, sample = gate.preflight_before(live, install, resource, source, _evidence_path(args.before))
        _run_bound_setup(args, live, install, setup, evidence, temporary, roots, image_stamp, before_sha, sample)


def _preflight_source(live, install, approved_manifest, full_slots):
    data = install / "data"
    for name in ("maintenance-pending.json", "maintenance-pending.next.json"):
        live.absent(data / "system" / name)
    live.absent(install / "active-release.next.json")
    try:
        selector = gate._live_json(live, install / "active-release.json", 65536)
    except FileNotFoundError:
        live.absent(install / ".r")
        resource, inactive, build = install, None, None
    else:
        _, build, inactive = gate._selection(selector, gate._path(str(install)), gate._path(str(data)))
        need(build is not None, gate.REFUSAL)
        resource = install / ".r" / build[:16]
    need(full_slots == (inactive is not None), gate.REFUSAL)
    manifest = gate._live_json(live, resource / gate.MANIFEST, gate.MANIFEST_LIMIT, approved_manifest)
    need(build is None or manifest["build_id"] == build, gate.REFUSAL)
    gate.desktop_image(live, resource, manifest)
    return resource, {"build_id": manifest["build_id"], "manifest_sha256": approved_manifest}


def _bound_command(setup, install, preview, result, diagnostic):
    # FileFunc.GetOptions does not parse whole-argument quotes such as
    # "/TARGET=C:\my path". Quote each value, not the NSIS switch. No shell.
    paths = [str(path) for path in (setup, install, preview, result, diagnostic)]
    need(all(path and not path.endswith(("/", "\\")) and not re.search(r'["\x00-\x1f]', path)
             for path in paths), gate.REFUSAL)
    command = f'"{setup}" /UPDATEBOUND /TARGET="{install}" /RECEIPT="{preview}" /RESULT="{result}" /DIAGNOSTIC="{diagnostic}"'
    need(len(command.encode("utf-16-le")) < 2 * 1023, gate.REFUSAL)
    return command


def _isolated_environment(parent, install, temporary):
    env = {key: value for key, value in parent.items()
           if not key.upper().startswith(("YICHEN_", "WEBVIEW2_", "TAURI_", "PYTHON", "VITE_"))
           and not key.upper().endswith(("_API_KEY", "_TOKEN", "_PASSWORD", "_PROXY"))
           and key.upper() not in {"NODE_OPTIONS", "SSLKEYLOGFILE"}}
    # Reuse the product's existing profile-only override on this approved same-installation case.
    identifier = hashlib.sha256(str(install).lower().encode("utf-8")).hexdigest()[:16]
    return {**env, "TEMP": str(temporary), "TMP": str(temporary),
            "YICHEN_LOCAL_TEST_INSTANCE_IDENTIFIER": f"io.yichen.desktop.localtest.{identifier}"}


def _run_bound_setup(args, live, install, setup, evidence, temporary, roots, image_stamp, before_sha, resource_sample):
    plain(evidence.parent)
    plain(temporary.parent)
    evidence.mkdir()
    temporary.mkdir()
    preview, result, diagnostic = (evidence / name for name in ("preview.json", "result.json", "setup-diagnostic.ini"))
    if args.full_slots:
        state = gate.refusal_snapshot(live, install)
        _write(evidence / "before-refusal.json", {"schema_version": 1, "installation": str(install),
                                                 "observed_ns": time.time_ns(), "state": state})
    env = _isolated_environment(os.environ, install, temporary)
    command = _bound_command(setup, install, preview, result, diagnostic)
    collector_sha = digest_file(Path(__file__))
    started_ns = time.time_ns()
    with subprocess.Popen(command, executable=setup, cwd=setup.parent, env=env, stdin=subprocess.DEVNULL, close_fds=True) as process:
        started = {"schema_version": 3, "pid": process.pid, "image": str(setup), "sha256": args.setup_sha256,
                   "mode": "bound_update", "roots": roots, "image_stamp": image_stamp,
                   "source_manifest_sha256": args.source_manifest_sha256, "collector_sha256": collector_sha,
                   "installation": str(install), "started_ns": started_ns, "resource_sample": resource_sample,
                   "before_sha256": before_sha}
        try:
            _observe_wrapper(process, started, args.full_slots, live, install, evidence, diagnostic, state if args.full_slots else None)
        except BaseException:
            if process.poll() is None:
                print("STOP: observation failed. Do not consent. Cancel in Setup if it is still waiting; "
                      "otherwise preserve the installation and let the process exit normally.", flush=True)
            raise


def _await_refusal(process, diagnostic):
    print("Decline at the real retention prompt. Do not consent until refusal is confirmed. "
          "If confirmation never appears, cancel in Setup; stopping collection does not cancel Setup.", flush=True)
    incomplete_since = None
    while process.poll() is None:
        try:
            raw = _read_diagnostic(diagnostic)
        except FileNotFoundError:
            raw = b""  # The installer may not have opened the diagnostic yet.
        except (ValueError, OSError):
            break  # A redirected or unreadable path is not an incomplete write.
        if len(raw) > gate.DIAGNOSTIC_LIMIT:
            break
        if raw:
            # A preview or a partial WriteFile isn't a refusal. After a consent
            # event appears, allow the writer to finish, but never infer approval.
            try:
                gate.read_refusal_prefix(raw, diagnostic, process.pid)
                return raw
            except ValueError:
                if incomplete_since is None and any(marker.encode("utf-16-le") in raw for marker in
                        ("stage=update_retention_consent", "stage=update_helper", "[final]")):
                    incomplete_since = time.monotonic()
        if incomplete_since is not None and time.monotonic() - incomplete_since >= 5:
            break
        time.sleep(0.25)
    return None


def _observe_wrapper(process, started, full_slots, live, install, evidence, diagnostic, state):
    _write(evidence / "setup-started.json", started)
    witnessed = False
    if full_slots:
        raw = _await_refusal(process, diagnostic)
        intact = False
        if raw is not None:
            try:
                observed = gate.refusal_snapshot(live, install)
                at_ns = time.time_ns()
                intact = raw == _read_diagnostic(diagnostic) and observed == state and process.poll() is None
            except (OSError, ValueError):
                intact = False
        if not intact:
            reason = "missing or invalid refusal event" if raw is None else "installation or prompt changed"
            print(f"STOP: {reason}. Do not consent. Cancel in Setup if still waiting; preserve all evidence.", flush=True)
        else:
            with (evidence / "refusal-diagnostic.ini").open("xb") as stream:
                stream.write(raw)
            _write(evidence / "after-refusal.json", {"schema_version": 1, "pid": process.pid, "installation": str(install),
                   "observed_ns": at_ns, "diagnostic_sha256": hashlib.sha256(raw).hexdigest(), "state": observed})
            witnessed = True
            print("Refusal observed with unchanged installation. The operator may now reconfirm in Setup.", flush=True)
    code = process.wait()
    exited = {**started, "exit_code": code, "exited_ns": time.time_ns()}
    if code == 0 and (not full_slots or witnessed):
        exited["resource_sample_after"] = gate.read_resource_sample(live)
    _write(evidence / "setup-exit.json", exited)
    need(code == 0 and (not full_slots or witnessed), gate.REFUSAL)
    need(exited["resource_sample_after"] == started["resource_sample"], gate.RESOURCE)


def _desktop_pending_absent(live, install):
    live.absent(install / "active-release.next.json")
    for suffix in (".json", ".next.json"):
        live.absent(install / "data" / "system" / ("maintenance-pending" + suffix))


def _require_new(path):
    plain(path.parent)
    need(path.parent.is_dir(), ROOT_LAUNCH)
    try:
        path.lstat()
    except FileNotFoundError:
        return
    raise ValueError(ROOT_LAUNCH)


def _prepared_probe(args, spec_path):
    discover = (args.person, args.workspace, args.original_title, args.added_title)
    if any(discover):
        need(all(discover), gate.NOTEBOOK)
        _require_new(spec_path)
        person, workspace, original, added = discover
        _, owner = gate._notebook_scope(person, workspace)
        need(original != added and all(re.fullmatch(r"QA Setup [a-zA-Z0-9 ._-]{1,96}", title)
                                       for title in (original, added)), gate.NOTEBOOK)
        return person, owner, discover, None, None
    raw = gate._read_bound(spec_path, 65536)
    spec = gate._decode_json(raw)
    _, owner = gate.notebook_probe(spec)
    return spec["person"], owner, None, spec, hashlib.sha256(raw).hexdigest()


def _bound_setup_exit(args, live, install, roots, collector_sha, resource_sample, selector):
    path = _evidence_path(args.setup_exit)
    need(path.name == "setup-exit.json", ROOT_LAUNCH)
    raw = gate._read_bound(path, 65536)
    receipt = gate._decode_json(raw)
    need(hashlib.sha256(raw).hexdigest() == args.setup_exit_sha256 and
         gate._fields(receipt, schema_version=3, mode="bound_update", exit_code=0, roots=roots, collector_sha256=collector_sha,
                      resource_sample=resource_sample, resource_sample_after=resource_sample)
         and same_path(receipt.get("installation"), install) and gate._pid(receipt.get("pid"))
         and type(receipt.get("started_ns")) is int and type(receipt.get("exited_ns")) is int
         and 0 < receipt["started_ns"] <= receipt["exited_ns"] <= time.time_ns(), ROOT_LAUNCH)
    session_id = selector.get("session_id")
    session = install / ".yu" / gate._session(gate._path(str(install)), session_id).name
    raw_result = gate._read_bound(_evidence_path(path.with_name("result.json")), 1024**2)
    result = gate._decode_json(raw_result)
    need(gate._fields(result, schema_version=1, outcome="committed", phase=gate.COMMITTED, session_id=session_id,
                      candidate_build_id=selector["active_build_id"], active_build_id=selector["active_build_id"]), ROOT_LAUNCH)
    live.file(session / "installer-result.json", limit=1024**2, expected_sha=hashlib.sha256(raw_result).hexdigest())
    journal = gate._live_json(live, session / gate.JOURNAL, 2 << 20)
    need(gate._fields(journal, schema_version=3, phase=gate.COMMITTED)
         and gate._fields(journal.get("activation"), candidate=selector)
         and gate._fields(journal.get("recovery_point"), previous_manifest_sha256=receipt.get("source_manifest_sha256"),
                          candidate_manifest_sha256=args.target_manifest_sha256)
         and type(journal.get("updated_at_ms")) is int
         and receipt["started_ns"] // 10**6 <= journal["updated_at_ms"] <= receipt["exited_ns"] // 10**6, ROOT_LAUNCH)
    return receipt


def _bridge_read(endpoint, operation, install, environment):
    # The documented client alone reads or uses the credential. Do not display its response on failure.
    try:
        client = plain(ROOT / BRIDGE_CLIENT)
        child = subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", str(client), "--endpoint-file", str(endpoint), operation],
                               cwd=install, env=environment, stdin=subprocess.DEVNULL,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=10,
                               creationflags=subprocess.CREATE_NO_WINDOW)
        need(child.returncode == 0 and len(child.stdout) <= 128 * 1024, NATIVE_READY)
        response = gate._decode_json(child.stdout)
        need(isinstance(response, dict) and response.get("ok") is True and isinstance(response.get("data"), dict), NATIVE_READY)
        return response["data"]
    except (OSError, ValueError, subprocess.SubprocessError):
        raise ValueError(NATIVE_READY) from None


def _observe_ready(live, install, app, started, previous_endpoint, person, owner, environment):
    data = install / "data"
    need(app.alive(), ROOT_LAUNCH)
    with live.pin_bridge_endpoint() as (endpoint, stamp):
        # The first-party bridge leaves endpoint.json after close. A stale file must not select an instance.
        need(stamp != previous_endpoint and started <= filetime_ns(stamp["written"]), NATIVE_READY)
        status = _bridge_read(endpoint, "status", install, environment)
        need(gate._fields(status, schema_version=1, pid=app.pid) and same_path(status.get("data_root"), data), NATIVE_READY)
        catalog = _bridge_read(endpoint, "control", install, environment).get("endpoints")
        need(isinstance(catalog, list) and any(gate._fields(route, method="GET", path=RUNTIME_ROUTE) for route in catalog),
             NATIVE_READY)
        runtime = _bridge_read(endpoint, "beichen-runtime-status", install, environment)
        ready = project_ready(status, runtime, app.pid, data, person, owner, time.time_ns())
        need(app.alive(), ROOT_LAUNCH)
        return ready


def _observe_root_desktop(live, install, expected, temporary, setup, person, owner):
    environment = _isolated_environment(os.environ, install, temporary)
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
            with launch.desktop(expected) as (app, active_image):
                started, _ = app.clock()
                bound_ns = time.time_ns()
                parent_pid = app.parent_pid()
                need(setup["exited_ns"] <= parent["started_ns"] <= started <= parent["exited_ns"] <= bound_ns
                     and parent_pid == parent["pid"] and len({setup["pid"], parent_pid, app.pid}) == 3, ROOT_LAUNCH)
                print(f"Desktop PID {app.pid} bound to the installation-root launch. Sign in with the approved isolated account.",
                      flush=True)
                need(input("When the normal account is ready, enter READY (do not exit yet): ").strip() == "READY", NATIVE_READY)
                ready = _observe_ready(live, install, app, started, prior_endpoint, person, owner, environment)
                print("Native Data and normal identity verified. Complete the assigned notebook check, then exit normally.", flush=True)
                row = app.exited(active_image, 1800)
                need(row["started_ns"] == started and bound_ns <= ready["observed_ns"] < row["exited_ns"], ROOT_LAUNCH)
            drained = launch.drain(60)
            return row, {"mode": ROOT_MODE, "parent": parent, "child_parent_pid": parent_pid,
                         "bound_ns": bound_ns, "ready": ready, "job_drained_ns": drained}
    except (Exception, KeyboardInterrupt):
        print("STOP: no cold-launch receipt. Preserve the case and close the isolated desktop normally if still open. "
              "Collection does not stop the app.", flush=True)
        raise


def observe_desktop(args):
    need(args.confirm_isolated_launch and sys.stdin.isatty(), ROOT_LAUNCH)
    need(all(gate.is_sha(value) for value in (args.setup_exit_sha256, args.root_manifest_sha256,
                                              args.target_manifest_sha256)), ROOT_LAUNCH)
    install = isolated_path(ROOT, args.installation)
    live = ReadOnlySetup(ROOT, install)
    spec_path, output = _evidence_path(args.probe), _evidence_path(args.output)
    need(spec_path != output, ROOT_LAUNCH)
    _require_new(output)
    person, owner, discover, spec, spec_sha = _prepared_probe(args, spec_path)
    collector_sha = digest_file(Path(__file__))
    path = install / "active-release.json"
    data = install / "data"
    with live.pin_update_roots() as roots, live.pin_temporary(args.temporary):
        _desktop_pending_absent(live, install)
        activation_raw = live.file(path, limit=65536, capture=True)
        activation_sha = hashlib.sha256(activation_raw).hexdigest()
        selector = gate._decode_json(activation_raw)
        base, active, _ = gate._selection(selector, gate._path(str(install)), gate._path(str(data)))
        need(active, ROOT_LAUNCH)
        resource = install / ".r" / active[:16]
        expected = resource / "yichen.exe"
        root_manifest = gate._live_json(live, install / gate.MANIFEST, gate.MANIFEST_LIMIT, args.root_manifest_sha256)
        manifest = gate._live_json(live, resource / gate.MANIFEST, gate.MANIFEST_LIMIT, args.target_manifest_sha256)
        need(root_manifest["build_id"] == base and manifest["build_id"] == active, ROOT_LAUNCH)
        resource_sample = gate.read_resource_sample(live)
        setup = _bound_setup_exit(args, live, install, roots, collector_sha, resource_sample, selector)
        with live.pin_image(install / "yichen.exe") as root_stamp, live.pin_image(expected) as stamp:
            root_pin = gate.desktop_image(live, install, root_manifest)
            image_pin = gate.desktop_image(live, resource, manifest)
            need(root_pin["stamp"] == root_stamp and image_pin["stamp"] == stamp, ROOT_LAUNCH)
            row, root_launch = _observe_root_desktop(live, install, expected, args.temporary, setup, person, owner)
            with live.cold_writer():
                _desktop_pending_absent(live, install)
                live.file(path, limit=65536, expected_sha=activation_sha)
                need(gate.read_resource_sample(live) == resource_sample, gate.RESOURCE)
                if discover:
                    spec = gate.discover_notebook_probe(live, data, *discover)
                else:
                    need(hashlib.sha256(gate._read_bound(spec_path, 65536)).hexdigest() == spec_sha, gate.NOTEBOOK)
                readback = gate.read_notebook_probe(live, data, spec)
    if discover:
        _write(spec_path, spec)
        spec_sha = digest_file(spec_path)
    _write(output, {**row, "schema_version": 2, "installation": str(install), "image_pin": image_pin,
                    "collector_sha256": collector_sha, "build_id": active, "manifest_sha256": args.target_manifest_sha256,
                    "probe_sha256": spec_sha, "sample": readback, "resource_sample": resource_sample,
                    "root_launch": {**root_launch, "roots": roots, "root_image_pin": root_pin,
                                    "setup_exit_sha256": args.setup_exit_sha256, "activation_sha256": activation_sha,
                                    "root_manifest_sha256": args.root_manifest_sha256}})


def observe_history(args):
    install = isolated_path(ROOT, args.installation)
    live = ReadOnlySetup(ROOT, install)
    reference = {name: {"path": str(_evidence_path(path)), "sha256": sha}
                 for name, path, sha in (("approved_plan", args.origin_plan, args.origin_plan_sha256),
                                         ("offline_verification", args.origin_report, args.origin_report_sha256))}
    target, origin, _ = gate._read_protected_origin(ROOT, install, reference)
    gate._verify_anchored_archive(live, install, origin)
    selector = gate._live_json(live, install / "active-release.json", 65536)
    installation, data = gate._path(str(install)), gate._path(str(install / "data"))

    def journal_for(activation):
        gate._selection(activation, installation, data)
        directory = install / ".yu" / gate._session(installation, activation["session_id"]).name
        raw = live.file(directory / gate.JOURNAL, limit=2 << 20, capture=True)
        return hashlib.sha256(raw).hexdigest(), gate._decode_json(raw)

    _, child = journal_for(selector)
    before = child["activation"]["previous"]
    history = {"schema_version": 2, "origin": reference, "sessions": []}
    seen = {selector["session_id"]}
    for _ in range(512):
        session = before["session_id"]
        need(session not in seen, gate.ANCESTRY)
        seen.add(session)
        sha, journal = journal_for(before)
        history["sessions"].append({"session_id": session, "journal_sha256": sha})
        if journal["candidate_version"] == "0.2.6":
            need(session == origin["committed_session_id"] and sha == origin["records"]["committed_journal"]["sha256"]
                 and before["active_build_id"] == target["build_id"], gate.ANCESTRY)
            _write(_evidence_path(args.output), history)
            return
        before = journal["activation"]["previous"]
    raise ValueError(gate.ANCESTRY)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    setup = commands.add_parser("setup")
    for name in ("installation", "setup", "evidence", "temporary", "before"):
        setup.add_argument(f"--{name}", required=True, type=Path)
    setup.add_argument("--setup-sha256", required=True)
    setup.add_argument("--source-manifest-sha256", required=True)
    setup.add_argument("--full-slots", action="store_true")
    setup.set_defaults(run=observe_setup)
    desktop = commands.add_parser("desktop")
    for name in ("installation", "temporary", "probe", "output", "setup-exit"):
        desktop.add_argument(f"--{name}", required=True, type=Path)
    for name in ("setup-exit-sha256", "root-manifest-sha256", "target-manifest-sha256"):
        desktop.add_argument(f"--{name}", required=True)
    desktop.add_argument("--confirm-isolated-launch", action="store_true", required=True)
    for name in ("person", "workspace", "original-title", "added-title"):
        desktop.add_argument(f"--{name}")
    desktop.set_defaults(run=observe_desktop)
    history = commands.add_parser("history")
    for name in ("installation", "output", "origin-plan", "origin-report"):
        history.add_argument(f"--{name}", required=True, type=Path)
    for name in ("origin-plan-sha256", "origin-report-sha256"):
        history.add_argument(f"--{name}", required=True)
    history.set_defaults(run=observe_history)
    args = parser.parse_args()
    try:
        need(os.name == "nt", "release.windows_required")
        args.run(args)
    except (OSError, ValueError, KeyError, TypeError, EOFError) as error:
        parser.exit(2, f"Collection failed: {error}\n")


if __name__ == "__main__":
    main()
