"""Real isolated NTFS/SQLite, inert programs and substituted process observations. No provider or network."""
from __future__ import annotations

from hashlib import sha256
import importlib
import json
import os
from pathlib import Path
import sqlite3
from types import SimpleNamespace

import pytest

from tests.release.test_private_github_release import asset, record
from tests.release.test_release_rolling_upgrade import (
    DESKTOP, UPDATER, _identity, _pin, _program, _put_note, _q1_to_026, _stamp, make_case, rehearsal,
)

pytestmark = pytest.mark.skipif(os.name != "nt", reason="live evidence requires NTFS")


def _record(root, path, value):
    return _pin(record(root, str(path), value))


def _read(path):
    return json.loads(path.read_bytes())


@pytest.fixture
def lane(rehearsal, monkeypatch):
    from tests.release.fixtures.local_setup_026 import q1_cases, q1_summary

    fixture = _q1_to_026(rehearsal, monkeypatch)
    gate, root, _, target, setup, descriptor, _ = fixture
    module = importlib.import_module("release_online_upgrade")
    collect = importlib.import_module("collect-online-rehearsal")
    publisher = importlib.import_module("publish-private-github-release")
    monkeypatch.setattr(collect, "ROOT", root)
    monkeypatch.setattr(collect.setup, "ROOT", root)
    monkeypatch.setattr(collect, "sys", SimpleNamespace(stdin=SimpleNamespace(isatty=lambda: True)))
    monkeypatch.setattr(gate, "W23_MANIFEST", _identity("0.2.3", gate.W23_BUILD)["manifest_sha256"])
    case = make_case(fixture, "online-origin", scenario="upgraded", prior_id=gate.W23_BUILD,
                     prior_manifest=gate.W23_MANIFEST)
    install = Path(case["installation"])
    _, _, anchor = gate._case(root, root / ".validation/rehearsal", case, fixture[2], target, setup, descriptor,
                              gate.digest_file(Path(gate.__file__).with_name("collect-setup-rehearsal.py")))
    asset(root, install / "data/system/data-root-writer.lock", b"lock")
    asset(root, install / ".r" / target["build_id"][:16] / gate.HELPER, UPDATER)
    temporary = install.parent / "t-a1234567"
    temporary.mkdir()
    cases = q1_cases(case)
    trial = _record(root, ".validation/local/review.json", {"schema_version": 2, "kind": gate.KIND, "target": target,
                    "cases": cases, "setup_descriptor_sha256": descriptor, "setup_sha256": setup["sha256"]})
    readers = _record(root, ".validation/local/readers.json", {"synthetic": True})
    common = {"schema_version": 1, "tag": "v0.2.6", "setup_from": gate.local_026_sources(),
              "target": {**target, "dependency_lock_sha256": "a" * 64}}
    approved = _record(root, ".validation/local/approved.json", {
        **common, "kind": gate.LOCAL_026_KIND, "candidate": "build/old", "notices_and_sources": {}, "setup_receipt": {},
        "data_protection": {"setup_rehearsal": trial, "after_activation": gate.AFTER_ACTIVATION, "source_readers": readers}})
    verified = _record(root, ".validation/local/offline-verification.json", {
        **common, "status": gate.LOCAL_026_VERIFIED, "plan_sha256": approved["sha256"],
        "local_assets": [{"role": "setup_executable", "sha256": setup["sha256"]}],
        "setup_descriptor_sha256": descriptor,
        "data_protection": {"after_activation": gate.AFTER_ACTIVATION, "setup_rehearsal_sha256": trial["sha256"],
                            "setup_cases": q1_summary(case["source_build_id"]), "source_readers_sha256": readers["sha256"],
                            "reviewed_codec_build_ids": sorted(row["build_id"] for row in common["setup_from"]),
                            "protected_origin": {"schema_version": 2, "installation": cases[1]["installation"]},
                            "online_origin": anchor}})
    origin = {"approved_plan": approved, "offline_verification": verified}
    inputs = importlib.import_module("release_source_inputs")
    tools = [asset(root, name, b"inert " + name.encode()) for name in sorted(inputs.ROLLING_INPUTS)]
    frozen = {"schema_version": 1, "scope": "first_party_build_sources_and_locks", "source_revision": "fixture",
              "files": [{k: item[k] for k in ("path", "size_bytes", "sha256")} for item in tools]}
    frozen["inputs_sha256"] = gate.digest(frozen)
    return SimpleNamespace(gate=gate, root=root, online=module, collect=collect, publisher=publisher, install=install,
                           temporary=temporary, origin=origin, frozen=frozen, prior=origin, source=target,
                           latest=gate.Q1_PUBLIC, machine=[], archive=anchor, fault=None)


def _promote(f):
    # Only local, inert response bytes; the actual promotion parser is shared with the public gate.
    n = 7 + len(f.machine)
    version = f"0.2.{n}"
    path = f.root / ".validation" / version
    root, publisher, source = f.root, f.publisher, f.source
    manifest = _program(version, sha256(version.encode()).hexdigest())
    manifest["program_files"].append({"path": "release-source-inputs.json", **_stamp(json.dumps(f.frozen).encode())})
    target = {"version": version, "build_id": manifest["build_id"], "manifest_sha256": _stamp(json.dumps(manifest).encode())["sha256"]}
    index = _record(root, path / "source-index.json", {"schema_version": 2, "predecessor": f.prior,
                    "sources": [{"path": "build/old/yichen-release-manifest.json", "build_id": source["build_id"],
                                 "sha256": source["manifest_sha256"]}]})
    readers = _record(root, path / "receipt.json", {"schema_version": 1, "kind": f.online.sources.KIND,
                      "status": f.online.sources.STATUS, "target": target, "source_index": index})
    sessions = [{"session_id": str(i) * 64, "journal_sha256": "4" * 64} for i in range(n - 1, 5, -1)]
    absolute = {k: {**v, "path": str(root / v["path"])} for k, v in f.origin.items()}
    history = _record(root, path / "history.json", {"schema_version": 2, "origin": absolute, "sessions": sessions})
    cases = [{"scenario": "full_slots", "source_build_id": source["build_id"],
              "artifacts": {"protected_history": history, "journal": {"sha256": "4" * 64}}}]
    trial = _record(root, path / "setup.json", {"schema_version": 2, "kind": f.gate.KIND, "target": target, "cases": cases})
    notice = {**target, "schema_version": 1, "supported_sources": [source["build_id"]], "notice": "Inert",
              "source_manifest_sha256": source["manifest_sha256"]}
    assets, bindings = [], {}
    for i, name in enumerate(sorted(publisher.MACHINE_CONTROLS | publisher.DELTA_CONTROLS | {"delta-001.bin"}), 1):
        body = {"update.json": json.dumps(notice).encode(), "delta-manifest.json": json.dumps(manifest).encode()}.get(name, b"inert")
        row = asset(root, f"dist/{version}/{name}", body)
        assets.append(row)
        bindings[name] = {"name": name, "id": i, "size": row["size_bytes"], "state": "uploaded",
                          "digest": "sha256:" + row["sha256"], "url": f"{publisher.REPOSITORY_API}/releases/assets/{i}"}
    common = {"repository_id": publisher.REPOSITORY_ID, "kind": "application", "tag": "v" + version, "source_commit": str(n) * 40}
    approved = _record(root, path / "approved.json", {
        **common, "schema_version": 4, "repository": publisher.REPOSITORY, "build_id": target["build_id"],
        "manifest_sha256": target["manifest_sha256"], "expected_latest_public": f.latest, "assets": assets,
        "source_manifest_sha256": source["manifest_sha256"], "source_build_ids": [source["build_id"]],
        "data_protection": {"setup_rehearsal": trial, "source_readers": readers}})
    release = _record(root, path / "published-release.json", {"id": 300 + n, "tag_name": common["tag"], "draft": False,
        "prerelease": False, "published_at": f"1970-01-01T00:00:{20 + (n-7)*10}Z",
        "url": f"{publisher.REPOSITORY_API}/releases/{300 + n}", "assets": list(bindings.values())})
    receipt = _record(root, path / "published-receipt.json", {
        **common, "schema_version": 1, "release_id": 300 + n, "plan_sha256": approved["sha256"],
        "published_release_sha256": release["sha256"],
        "status": "published_public_verified", "assets": bindings, "public_predecessor": f.latest, "machine_history": f.machine})
    f.approval = {"approved_plan": approved, "published_receipt": receipt}
    f.path, f.manifest, f.n, f.target, f.clock = path, manifest, n, target, 20 + (n - 7) * 10
    _record(root, path / "release-source-inputs.json", f.frozen)
    f.args = SimpleNamespace(confirm_isolated_online=True, output=path / f.online.REPORT_NAME, added_title=f"QA Setup hop-{n}",
                             approved_plan=approved["path"], approved_plan_sha256=approved["sha256"],
                             published_receipt=receipt["path"], published_receipt_sha256=receipt["sha256"],
                             installation=f.install, temporary=f.temporary, target_inputs=path / "release-source-inputs.json")


def _prepare(f, live):
    lane, gate, install = live.lane, f.gate, f.install
    before = lane.before
    active = gate._session(install, before["session_id"])
    prior = _read(active / gate.JOURNAL)
    sid = sha256(("task:" + str(f.n)).encode()).hexdigest()
    task = live.tasks / ("u-" + sid[:12])
    req = {"program_root": str(lane.resource), "data_root": str(install / "data"), "installation_root": str(install),
           "candidate_root": str(task / "program"), "backup_root": str(install / ".yu"), "session_id": sid,
           "expected_build_id": lane.target["build_id"]}
    offer = {"backup_session": str(active), "backup_version": prior["previous_version"],
             "backup_build_id": before["previous_build_id"], "removes_p17_recovery": False,
             "inactive_slot": str(install / ".r" / before["previous_build_id"][:16]), "confirmation_sha256": "b" * 64}
    prepared = {"schema_version": 1, "task_id": sid, "candidate_root": str(task / "program"),
                "request": req, "notice": lane.notice, "retention_offer": offer}
    if f.fault == "unsupported_offer":
        prepared["notice"] = {**lane.notice, "supported_sources": ["1" * 64]}
    if not (live.state / "owner.json").exists():
        _record(f.root, live.state / "owner.json", {"schema_version": 1, "installation_root": str(install),
                                                   "base_build_id": gate.W23_BUILD})
        asset(f.root, live.helper, UPDATER)
    _record(f.root, task / "prepared.json", prepared)
    _record(f.root, task / "program" / gate.MANIFEST, f.manifest)
    if f.fault == "ambiguous":
        (live.tasks / ("u-" + "a" * 12)).mkdir()
    if f.fault == "pending":
        _record(f.root, install / "data/system/maintenance-pending.json", {})
    return prepared


def _commit(f, live, before, prepared):
    gate, root, install, lane = f.gate, f.root, f.install, live.lane
    offer, req = prepared["retention_offer"], prepared["request"]
    sid = req["session_id"]
    prior_dir, session = Path(offer["backup_session"]), gate._session(install, sid)
    prior = _read(prior_dir / gate.JOURNAL)
    old = session / "old-data"
    holder = install.parent / ("inert-" + str(f.n))
    holder.mkdir()
    inactive = Path(offer["inactive_slot"])
    inactive.rename(holder / "retired")
    for name in ("old-data", gate.INVENTORY, "candidate-manifest.json"):
        if (prior_dir / name).exists():
            (prior_dir / name).rename(holder / name)
    relative = gate.notebook_probe(lane.probe)[0]
    data = []
    for name in [*lane.data_pins, relative]:
        raw = (install / "data" / name).read_bytes()
        asset(root, old / name, raw)
        data.append({"path": name, **_stamp(raw)})
    saved = _record(root, session / gate.INVENTORY, {"schema_version": 2, "data_scope": gate.BACKUP_SCOPE,
                    "inventory": {"program": [], "program_directories": [], "data": data}})
    _record(root, session / "owner.json", {"schema_version": 1, "request": req, "directory": live.stamp(session)})
    _record(root, session / "candidate-manifest.json", f.manifest)
    _record(root, lane.selected / gate.MANIFEST, f.manifest)
    _record(root, lane.selected / "release-source-inputs.json", f.frozen)
    asset(root, lane.selected / "yichen.exe", DESKTOP)
    asset(root, lane.selected / gate.HELPER, UPDATER)
    plan = {"offer": offer, "prior_request": prior["request"],
            "raw_active": (install / "active-release.json").read_bytes().decode("utf-8"),
            "current_manifest_sha256": lane.source["manifest_sha256"], "candidate_build_id": lane.target["build_id"],
            "candidate_manifest_sha256": lane.target["manifest_sha256"], "inactive": {"path": str(inactive),
                "identity": before["slots"][inactive.name]["identity"],
                "manifest_sha256": before["slots"][inactive.name]["manifest"]["sha256"]}}
    _record(root, session / "retention-intent.json", {"schema_version": 2, "new_session_id": sid, "plan": plan,
                                                     "human_explicit_waiver": False})
    _record(root, session / "retention-result.json", {"schema_version": 1, "new_session_id": sid, "outcome": "retired",
             "confirmation_sha256": offer["confirmation_sha256"], "error_code": None})
    selected = {**lane.before, "session_id": sid, "active_build_id": lane.target["build_id"],
                "previous_build_id": lane.source["build_id"]}
    point = {"schema_version": 2, "installation": before["installation"], "data": before["data"],
             "previous_manifest_sha256": lane.source["manifest_sha256"], "candidate_manifest_sha256": lane.target["manifest_sha256"],
             "session": gate.directory_id(live.stamp(session)), "data_snapshot": gate.directory_id(live.stamp(old)),
             "previous_program": gate.directory_id(live.stamp(lane.resource)),
             "retirement_approval_sha256": offer["confirmation_sha256"]}
    journal = {"schema_version": 3, "phase": gate.COMMITTED, "error_code": None, "inventory_sha256": saved["sha256"],
               "updated_at_ms": (f.clock + 4) * 1000, "previous_version": lane.source["version"], "candidate_version": lane.target["version"],
               "activation": {"previous": lane.before, "candidate": selected}, "program_only_validation": {"scope": gate.SAME_CONTRACT,
               "data_snapshot_unchanged": True, "owner_contracts_unchanged": True, "authenticated_owner_readback_performed": False},
               "request": req, "recovery_point": point}
    if f.fault == "setup_instead":
        journal["setup_archive_descriptor_sha256"] = "b" * 64
    _record(root, session / gate.JOURNAL, journal)
    _record(root, install / "active-release.json", selected)


def _process(pid, path, start, end):
    return {"pid": pid, "image": str(path), "exit_code": 0, "started_ns": start, "exited_ns": end}


def _ready(f, pid, ns, owner):
    return {"pid": pid, "data_root": str(f.install / "data"), "identity_digest": owner, "phase": "normal_ready",
            "worker_mode": "normal", "identity_epoch": 1, "worker_generation": 1, "observed_ns": ns}


def _observe(f, monkeypatch):
    def handoff(live, install, source_image, helper_image, *, temporary, person, owner, expected_args, checkpoint):
        assert install == f.install and temporary == f.temporary and person == "d" * 64
        start = (f.clock + 1) * 10**9
        prepared = _prepare(f, live)
        snapshot = checkpoint()
        if f.fault != "unchanged":
            _commit(f, live, snapshot["state"], prepared)
        return {"schema_version": 1, "mode": "online_desktop",
                "parent": _process(100, install / "yichen.exe", start, start + 2000),
                "desktop": _process(101, source_image, start + 1000, start + 100000),
                "helper": _process(102, helper_image, start + 6000, start + 4 * 10**9),
                "desktop_parent_pid": 100, "helper_parent_pid": 101, "ready": _ready(f, 101, start + 5000, owner),
                "desktop_bound_ns": start + 3000, "helper_bound_ns": start + 2 * 10**9,
                "helper_args": expected_args, "preview_ns": start + 10**9, "consent_release_ns": start + 2 * 10**9 + 10,
                "job_drained_ns": start + 4 * 10**9 + 5, "checkpoint": snapshot}

    def desktop(live, install, image, temporary, boundary, person, owner):
        assert boundary["pid"] == 102 and temporary == f.temporary and person == "d" * 64
        attempt = len(f.observed)
        f.observed.append(image)
        pid, parent = 103 + 2 * attempt, 104 + 2 * attempt
        start = (f.clock + 6 + attempt) * 10**9
        if not attempt:
            path = install / "data" / f.gate.notebook_probe(live.lane.probe)[0]
            suffix, sec = f"hop-{f.n}", f.clock + 6
            added = {"document_id": suffix, "operation_id": "initial-" + suffix}
            with sqlite3.connect(path) as db:
                _put_note(db, added, f"1970-01-01T00:00:{sec}.100Z", version=3)
                _put_note(db, {**added, "operation_id": "saved-" + suffix}, f"1970-01-01T00:00:{sec}.200Z", revision=2,
                          body=f"After upgrading YiChen, I wrote and reopened this note. {suffix}", version=3)
            db.close()
        return _process(pid, image, start, start + 300_000_000), {
            "mode": "cold_root", "parent": _process(parent, install / "yichen.exe", start - 2000, start + 2000),
            "child_parent_pid": parent, "bound_ns": start + 3000, "job_drained_ns": start + 300_001_000,
            "ready": _ready(f, pid, start + 4000, owner)}

    monkeypatch.setattr(f.collect, "observe_handoff", handoff)
    monkeypatch.setattr(f.collect.setup, "_observe_root_desktop", desktop)
    f.observed = []
    f.collect.collect(f.args)


def _hop(f, monkeypatch):
    _promote(f)
    _observe(f, monkeypatch)
    assert f.observed == [f.install / ".r" / f.target["build_id"][:16] / "yichen.exe"] * 2
    f.prior = {k: {**v, "path": Path(v["path"]).relative_to(f.root).as_posix()} for k, v in f.approval.items()}
    f.prior["online_rehearsal"] = {"path": str(f.args.output), "sha256": f.gate.digest_file(f.args.output)}
    delivered = f.gate.delivered_source(f.root, f.prior)
    assert delivered.identity == f.target
    f.source, f.machine, f.latest = f.target, delivered.machine_history, delivered.latest
    return _read(f.args.output)


def test_same_q1_upgrade_installation_advances_026_027_028_without_a25(lane, monkeypatch):
    f = lane
    first = _hop(f, monkeypatch)
    first_sha = f.prior["online_rehearsal"]["sha256"]
    second = _hop(f, monkeypatch)
    assert first["source"]["version"] == "0.2.6" and first["prior_online_sha256"] is None
    assert second["prior_online_sha256"] == first_sha and first["sessions"] == second["sessions"][1:]
    assert len(second["sessions"]) == 3 and second["sessions"][-1]["session_id"] == f.archive["session_id"]
    assert first["target"] == second["source"] and second["target"]["version"] == "0.2.8"
    assert first["installation"] == second["installation"] == str(f.install)
    assert first["notebook_reopen"]["sample"]["original"] == second["notebook_reopen"]["sample"]["original"]
    # Original paged note and workbook, plus one new note at each of 026, 027 and 028.
    assert [hop["notebook_reopen"]["sample"]["row_counts"]["documents"] for hop in (first, second)] == [4, 5]
    first_session = f.gate._session(f.install, first["selection"]["session_id"])
    assert not (first_session / "old-data").exists() and (first_session / f.gate.JOURNAL).is_file()
    (first_session / f.gate.JOURNAL).write_bytes(b"{}")
    with pytest.raises(ValueError, match="live_member_changed"):
        f.gate.delivered_source(f.root, f.prior)


@pytest.mark.parametrize("fault", ["no_permission", "wrong_installation", "collector_changed", "other_source_snapshot",
                                   "pending", "unsupported_offer",
                                   "ambiguous", "setup_instead", "unchanged"])
def test_no_target_launch_before_exact_desktop_commit(lane, monkeypatch, fault):
    f = lane
    _promote(f)
    f.fault = fault
    if fault == "no_permission":
        f.args.confirm_isolated_online = False
    if fault == "wrong_installation":
        f.args.installation = f.root / ".work/ugproof-111111111111/i"
    if fault == "collector_changed":
        (f.root / f.online.COLLECTOR).write_bytes(b"different collector")
    if fault == "other_source_snapshot":
        f.args.target_inputs.write_bytes(b"{}")
    with pytest.raises((ValueError, FileNotFoundError)):
        _observe(f, monkeypatch)
    assert not f.observed and not f.args.output.exists()
    if fault in ("no_permission", "wrong_installation", "collector_changed", "other_source_snapshot"):
        assert not list(f.install.parent.glob("yc-*"))


@pytest.mark.parametrize("fault", ["published_late", "backdated", "offer", "old_approval", "handoff", "source", "prepared",
                                   "local_backup", "missing_proof", "replay_setup", "missing_cold_backup",
                                   "wrong_owner", "different_database", "missing_slot", "unresolved"])
def test_a_promoted_build_is_not_a_successful_hop_without_independent_evidence(lane, monkeypatch, fault):
    f = lane
    report = _hop(f, monkeypatch)
    session = f.gate._session(f.install, report["selection"]["session_id"])
    if fault in ("published_late", "backdated"):
        path = f.path / "published-release.json"
        stamp = "1970-01-01T00:00:01Z" if fault == "backdated" else "2030-01-01T00:00:01Z"
        _record(f.root, path, {**_read(path), "published_at": stamp})
        report["published_release_sha256"] = f.gate.digest_file(path)
        if fault == "published_late":
            receipt = f.path / "published-receipt.json"
            pin = _record(f.root, receipt, {**_read(receipt), "published_release_sha256": report["published_release_sha256"]})
            report["publication"]["published_receipt"]["sha256"] = pin["sha256"]
            f.prior["published_receipt"]["sha256"] = pin["sha256"]
    elif fault == "offer":
        report["handoff"]["helper_args"][4] = "a" * 64
    elif fault == "old_approval":
        report["handoff"]["consent_release_ns"] = (f.clock + 4) * 10**9
    elif fault == "handoff":
        report["handoff"]["helper_parent_pid"] += 1
    elif fault == "source":
        report["source"]["build_id"] = f.gate.local_026_sources()[1]["build_id"]
    elif fault == "prepared":
        path = next(f.install.parent.glob("yc-*/update/u-*/prepared.json"))
        _record(f.root, path, {**_read(path), "task_id": "a" * 64})
    elif fault == "local_backup":
        local = next((f.install / ".yu").glob("u-*/local-023-to-024-recovery")).parent
        (local / "old-data/postgres/cluster/PG_VERSION").write_bytes(b"19\n")
    elif fault == "missing_proof":
        del f.prior["online_rehearsal"]
    elif fault == "replay_setup":
        proof = report["notebook_write"]["root_launch"]
        proof["setup_exit_sha256"] = proof.pop("handoff_sha256")
    elif fault == "missing_cold_backup":
        (session / "old-data/qa-setup-rehearsal/sample.bin").rename(session / "removed")
    elif fault == "wrong_owner":
        report["notebook_reopen"]["root_launch"]["ready"]["identity_digest"] = "0" * 64
    elif fault == "different_database":
        present = f.install / "data" / f.gate.notebook_probe(report["notebook_probe"])[0]
        present.rename(present.with_suffix(".old"))
        present.write_bytes(present.with_suffix(".old").read_bytes())
    elif fault == "missing_slot":
        (f.install / ".r" / report["source"]["build_id"][:16]).rename(f.install.parent / "lost-slot")
    else:
        _record(f.root, session / "retention-result.next.json", {})
    if "online_rehearsal" in f.prior:
        f.prior["online_rehearsal"] = _record(f.root, f.args.output, report)
    with pytest.raises((ValueError, FileNotFoundError)):
        f.gate.delivered_source(f.root, f.prior)


def test_state_reader_cannot_read_arbitrary_siblings_even_inside_isolation(lane):
    f = lane
    _promote(f)
    bound = f.online.bind_lane(f.root, f.approval, *f.gate.public_approval(f.root, f.approval))
    live = f.online.ReadOnlyOnline(f.root, bound)
    for outside in (live.state / "private.json", live.state / "update/u-123456789abc/program/yichen.exe",
                    f.install.parent / "yc-123456789abc/owner.json", live.state / "../owner.json"):
        with pytest.raises(ValueError, match="online_preview"):
            live.file(outside, limit=4096)
