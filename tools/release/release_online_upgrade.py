"""Require one observed desktop delta per public hop, independently of Setup.

The online lane starts with the flat W23 -> Q1 -> local 026 Setup case.
The protected W22 -> W23 -> Q1 -> 026 lane continues through Setup.  Neither
is a user installation.  Reading a receipt must never launch a process.
"""
from __future__ import annotations

from contextlib import contextmanager, ExitStack
from dataclasses import dataclass
from datetime import datetime, timezone
from hashlib import sha256
from importlib import import_module
from pathlib import Path
import re
import time

import release_rolling_upgrade as gate
import release_upgrade_sources as sources
from release_data_guard import HELPER, _member
from release_online_handoff import verify_handoff
from release_provenance import canonical, digest, need, rows
from release_setup_launch import verify_root_launch
from release_setup_live import ReadOnlySetup, directory_id, isolated_path
from release_source_inputs import ROLLING_INPUTS, _decode_json, digest_file
from release_upgrade_sources import bound_json, is_sha
from verify_internal_maintenance import _read_bound

KIND = "public_windows_online_rehearsal"
ERROR = "release.rolling_upgrade_online_rehearsal_unproved"
PUBLICATION = "release.rolling_upgrade_online_publication_unproved"
PREVIEW = "release.rolling_upgrade_online_preview_unproved"
COMMIT = "release.rolling_upgrade_online_commit_unproved"
COLLECTOR = "tools/release/collect-online-rehearsal.py"
REPORT_NAME = "online-rehearsal.json"
MAX_REPORT = 2 << 20
TASK_NAME = re.compile(r"u-[0-9a-f]{12}")


def _read_report(root, ref):
    path, report = bound_json(root, ref, limit=MAX_REPORT)
    need(path.name == REPORT_NAME and path.parent != root / ".validation"
         and gate._fields(report, schema_version=1, kind=KIND), ERROR)
    return report


def _pins(root, refs):
    # The history collector emits absolute paths while source indexes may
    # be workspace-relative. Pin the same file, not the spelling of its path.
    result = {}
    for key, ref in refs.items():
        need(set(ref) == {"path", "sha256"} and is_sha(ref["sha256"]), PUBLICATION)
        path = sources.scoped_path(root, ref["path"], (".validation",))
        result[key] = {"path": path.relative_to(root).as_posix(), "sha256": ref["sha256"]}
    return result


def _publication(root, approval, plan, receipt):
    publisher = import_module("publish-private-github-release")
    path = sources.scoped_path(root, approval["published_receipt"]["path"], (".validation",))
    raw = _read_bound(path.with_name("published-release.json"), MAX_REPORT)
    release_sha = sha256(raw).hexdigest()
    need(release_sha == receipt["published_release_sha256"], PUBLICATION)
    release = _decode_json(raw)
    assets = receipt["assets"]
    need(gate._fields(release, id=receipt["release_id"], tag_name=plan["tag"], draft=False, prerelease=False,
                      url=f"{publisher.REPOSITORY_API}/releases/{receipt['release_id']}")
         and isinstance(release["assets"], list) and len(release["assets"]) == len(assets)
         and {item["name"]: item for item in release["assets"]} == assets, PUBLICATION)
    published = datetime.strptime(release["published_at"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    published_ns = int(published.timestamp()) * 10**9
    # Same byte inputs as SignedRelease::offer_id, not a digest of re-encoded JSON.
    controls = {item["name"]: item for item in plan["assets"]}
    note = controls["update.json"]
    _, notice = bound_json(root, {k: note[k] for k in ("path", "sha256")}, areas=sources.RELEASE_AREAS)
    need(gate._fields(notice, version=plan["tag"][1:], build_id=plan["build_id"],
                      manifest_sha256=plan["manifest_sha256"], supported_sources=plan["source_build_ids"],
                      source_manifest_sha256=plan["source_manifest_sha256"]), PUBLICATION)
    offer = sha256(bytes.fromhex(note["sha256"]) + bytes.fromhex(controls["update-delta.json"]["sha256"])).hexdigest()
    # The v1 native prepared record deliberately omits this signed field.
    del notice["source_manifest_sha256"]
    return release_sha, published_ns, notice, offer


@dataclass(frozen=True)
class Lane:
    installation: Path
    binding: dict
    published_ns: int
    notice: dict
    expected_args: list
    base_commit: dict
    local_pins: dict
    before: dict
    activation_pin: dict
    sessions: list
    probe: dict
    reopened: dict
    data_pins: dict

    @property
    def source(self):
        return self.binding["source"]

    @property
    def target(self):
        return self.binding["target"]

    @property
    def resource(self):
        return self.installation / ".r" / self.source["build_id"][:16]

    @property
    def selected(self):
        return self.installation / ".r" / self.target["build_id"][:16]


def _previous_online(root, predecessor, delivery, origin, install):
    # Never replay an old reader against a lane that has advanced. Bind the
    # exact prior proof admitted by this publication, and walk compact journals.
    need(set(predecessor) == {"approved_plan", "published_receipt", "online_rehearsal"}, PUBLICATION)
    approval = {key: predecessor[key] for key in ("approved_plan", "published_receipt")}
    prior, _, receipt, prior_origin = gate.public_approval(root, approval)
    report = _read_report(root, predecessor["online_rehearsal"])
    need(prior.machine_history == delivery.machine_history[:-1] and _pins(root, prior_origin) == _pins(root, origin)
         and gate._fields(report, publication=_pins(root, approval), target=prior.identity, origin=_pins(root, origin),
                          installation=str(install),
                          published_release_sha256=receipt["published_release_sha256"])
         and len(report["sessions"]) == len(delivery.machine_history)
         and gate._fields(report["sessions"][0], journal_sha256=report["records"]["journal"]["sha256"])
         and gate._fields(report["records"]["activation"], sha256=report["notebook_reopen"]["root_launch"]["activation_sha256"]),
         PUBLICATION)
    return prior, report


def bind_lane(root, approval, delivery, plan, published, origin):
    release_sha, published_ns, notice, offer = _publication(root, approval, plan, published)
    _, readers = bound_json(root, plan["data_protection"]["source_readers"])
    _, index = bound_json(root, readers["source_index"])
    need(gate._fields(readers, schema_version=1, kind=sources.KIND, status=sources.STATUS, target=delivery.identity)
         and gate._fields(index, schema_version=2)
         and sum(gate._fields(row, build_id=plan["source_build_ids"][0], sha256=plan["source_manifest_sha256"])
                 for row in index["sources"]) == 1, PUBLICATION)
    predecessor = index["predecessor"]
    initial, anchor, rehearsal = gate._local_delivery(root, origin, online=True)
    q1 = gate.local_026_sources()[0]
    cases = [case for case in rehearsal["cases"] if gate._fields(case, scenario="upgraded", source_build_id=q1["build_id"])]
    need(len(cases) == 1 and gate._fields(anchor, schema_version=1)
         and isolated_path(root, anchor["installation"]) == isolated_path(root, cases[0]["installation"]), ERROR)
    install = isolated_path(root, anchor["installation"])
    refs = cases[0]["artifacts"]
    _, base = bound_json(root, refs["journal"], limit=2 << 20)
    _, cold = bound_json(root, refs["cold"])
    _, probe = bound_json(root, refs["notebook_probe"])
    _, reopened = bound_json(root, refs["notebook_reopen"])
    activation = anchor["activation"]
    sessions = [{"session_id": anchor["session_id"], "journal_sha256": refs["journal"]["sha256"]}]
    selected = base["activation"]["candidate"]
    pins = anchor["local_protection"]
    need(gate._fields(selected, session_id=anchor["session_id"], base_build_id=gate.W23_BUILD,
                      active_build_id=initial["build_id"], previous_build_id=q1["build_id"])
         and gate._fields(activation, sha256=refs["activation"]["sha256"])
         and gate._fields(pins["local_journal"], sha256=refs["prior_journal"]["sha256"])
         and gate._fields(pins["local_inventory"], sha256=refs["preserved_inventory"]["sha256"])
         and gate._fields(pins["local_data_certificate"], sha256=refs["prior_data_certificate"]["sha256"])
         and gate._fields(pins["local_owner"], sha256=refs["prior_owner"]["sha256"])
         and gate._fields(reopened, probe_sha256=refs["notebook_probe"]["sha256"])
         and gate._fields(reopened["root_launch"], activation_sha256=activation["sha256"]), ERROR)
    path = gate._path(str(install))
    gate._committed(base, q1, initial, path, path / "data", refs["backup_inventory"]["sha256"],
                    base["activation"]["previous"], selected)
    if len(delivery.machine_history) == 1:
        need(_pins(root, predecessor) == _pins(root, origin) and plan["expected_latest_public"] == gate.Q1_PUBLIC, PUBLICATION)
        source, previous_sha = initial, None
    else:
        prior, prior_proof = _previous_online(root, predecessor, delivery, origin, install)
        source, previous_sha = prior.identity, predecessor["online_rehearsal"]["sha256"]
        need(prior.latest == plan["expected_latest_public"] and prior_proof["sessions"][-1] == sessions[0]
             and prior_proof["notebook_reopen"]["resource_sample"] == reopened["resource_sample"]
             and prior_proof["notebook_reopen"]["root_launch"]["roots"] == reopened["root_launch"]["roots"]
             and prior_proof["notebook_reopen"]["root_launch"]["root_image_pin"] == reopened["root_launch"]["root_image_pin"]
             and all(prior_proof["notebook_probe"][key] == probe[key] for key in ("person", "workspace", "original")), ERROR)
        sessions = prior_proof["sessions"]
        probe, reopened = prior_proof["notebook_probe"], prior_proof["notebook_reopen"]
        selected, activation = prior_proof["selection"], prior_proof["records"]["activation"]
    need(plan["source_build_ids"] == [source["build_id"]] and plan["source_manifest_sha256"] == source["manifest_sha256"]
         and gate._fields(selected, base_build_id=gate.W23_BUILD, active_build_id=source["build_id"],
                          session_id=sessions[0]["session_id"])
         and delivery.identity["build_id"][:16] not in (gate.W23_BUILD[:16], source["build_id"][:16])
         and gate._fields(reopened, build_id=source["build_id"], manifest_sha256=source["manifest_sha256"])
         and gate._selection(selected, path, path / "data")[2]
         and gate.notebook_probe(probe)[1] == reopened["sample"]["owner_digest"], ERROR)
    binding = {"schema_version": 1, "kind": KIND, "installation": str(install),
               "origin": _pins(root, origin), "publication": _pins(root, approval),
               "published_release_sha256": release_sha, "prior_online_sha256": previous_sha,
               "source": source, "target": delivery.identity}
    expected = ["update-online-desktop", str(install), delivery.identity["version"], delivery.identity["build_id"], offer, "upgrade"]
    return Lane(install, binding, published_ns, notice, expected, base, pins, selected, activation, sessions,
                probe, reopened, gate._data_pins(cold))


class ReadOnlyOnline(ReadOnlySetup):
    """Only the source helper and per-task public controls may be outside i/."""

    def __init__(self, root, lane):
        super().__init__(root, lane.installation)
        self.lane = lane
        # Mirror Rust installation_digest on the canonical recorded path,
        # including a verbatim Windows prefix where present.
        recorded = lane.before["installation_root"]
        need(gate._path(recorded) == gate._path(str(self.installation)), PREVIEW)
        self.state = self.installation.parent / ("yc-" + sha256(recorded.lower().encode()).hexdigest()[:12])
        self.tasks = self.state / "update"
        manifest = gate._live_json(self, lane.resource / gate.MANIFEST, gate.MANIFEST_LIMIT, lane.source["manifest_sha256"])
        self.member = _member(manifest, HELPER)
        need(is_sha(self.member["sha256"]) and type(self.member["size_bytes"]) is int
             and 0 < self.member["size_bytes"] <= 64 << 20, PREVIEW)
        self.helper = self.state / ("desktop-helper-" + self.member["sha256"]) / "yichen-updater.exe"
        need(gate.desktop_image(self, lane.resource, manifest) == lane.reopened["image_pin"], PREVIEW)
        gate._file_pin(self, lane.resource / HELPER, self.member, 64 << 20)

    @contextmanager
    def _parents(self, path):
        if path.is_relative_to(self.installation):
            with super()._parents(path):
                yield
            return
        need(path.is_relative_to(self.state), PREVIEW)
        parts = path.relative_to(self.state).parts
        need(path in (self.state / "owner.json", self.tasks, self.helper)
             or (len(parts) in (3, 4) and parts[0] == "update" and TASK_NAME.fullmatch(parts[1])
                 and parts[2:] in (("prepared.json",), ("program", gate.MANIFEST))), PREVIEW)
        with ExitStack() as stack:
            for parent in reversed(path.parents):
                stack.enter_context(self._open(parent, True))
            yield

    def task_names(self):
        try:
            names = self.children(self.tasks)
        except FileNotFoundError:
            return set()
        need(all(TASK_NAME.fullmatch(name) for name in names), PREVIEW)
        return names

    def prepared(self, name):
        need(TASK_NAME.fullmatch(name), PREVIEW)
        lane = self.lane
        owner = gate._live_json(self, self.state / "owner.json", 16384)
        need(gate._fields(owner, schema_version=1, installation_root=lane.before["installation_root"],
                          base_build_id=gate.W23_BUILD), PREVIEW)
        task = self.tasks / name
        controls = {
            "helper": self.file(self.helper, limit=64 << 20, pin=True, size=self.member["size_bytes"],
                                expected_sha=self.member["sha256"]),
            "prepared": self.file(task / "prepared.json", limit=1 << 20, pin=True),
            "candidate": self.file(task / "program" / gate.MANIFEST, limit=gate.MANIFEST_LIMIT,
                                   expected_sha=lane.target["manifest_sha256"], pin=True),
        }
        row = gate._live_json(self, task / "prepared.json", 1 << 20, controls["prepared"]["sha256"])
        session = row["task_id"]
        path = gate._path(str(self.installation))
        candidate = gate._path(str(task / "program"))
        need(is_sha(session) and name == "u-" + session[:12]
             and gate._fields(row, schema_version=1, notice=lane.notice)
             and gate._paths(row, candidate_root=candidate)
             and gate._fields(row["request"], session_id=session, expected_build_id=lane.target["build_id"])
             and gate._paths(row["request"], installation_root=path, program_root=gate._path(str(lane.resource)),
                             data_root=path / "data", backup_root=path / ".yu", candidate_root=candidate)
             and gate._fields(row["retention_offer"], backup_build_id=lane.before["previous_build_id"],
                              removes_p17_recovery=False)
             and is_sha(row["retention_offer"]["confirmation_sha256"])
             and not row["retention_offer"].get("preserves_local_023_to_024_recovery")
             and not row["retention_offer"].get("preserves_unresolved_cleanup"), PREVIEW)
        return row, controls

    def prior(self):
        lane = self.lane
        base = gate.walk_commits(self, self.installation, lane.sessions, selected=lane.before, version=lane.source["version"],
                                 manifest=lane.source["manifest_sha256"], through_ms=lane.published_ns // 10**6)
        need(base == lane.base_commit, PREVIEW)
        gate.verify_flat_protection(self, self.installation, base["activation"]["previous"], expected=lane.local_pins)
        _check_samples(self, lane, self.installation / "data", live_data=True)
        return self.snapshot()

    def snapshot(self):
        state = gate.refusal_snapshot(self, self.installation)
        need(gate._fields(state, selector=self.lane.before, pointer=self.lane.activation_pin,
                          **self.lane.reopened["root_launch"]["roots"])
             and state["journal"]["sha256"] == self.lane.sessions[0]["journal_sha256"]
             and gate.read_resource_sample(self) == self.lane.reopened["resource_sample"], PREVIEW)
        return state

    def checkpoint(self, before, tasks):
        current = self.task_names()
        need(tasks < current and len(current - tasks) == 1, PREVIEW)
        prepared, controls = self.prepared(next(iter(current - tasks)))
        session = prepared["task_id"]
        with self.cold_writer():
            need(self.snapshot() == before and "u-" + session not in before["sessions"], PREVIEW)
            _check_samples(self, self.lane, self.installation / "data", live_data=True)
        return {"state": before, "task_id": session, "controls": controls}


def _check_samples(live, lane, data, *, live_data=False):
    for name, marker in lane.data_pins.items():
        gate._file_pin(live, data / name, marker, 1024**2)
    sample = gate.read_notebook_probe(live, data, lane.probe)
    previous = lane.reopened["sample"]
    # A cold backup is a different file, but must reproduce the prior sample
    # and the entire logical database, including every receipt and history row.
    need(sample == (previous if live_data else {**previous, "database": sample["database"]}), gate.NOTEBOOK)


def _collector(root, inputs, *, executing):
    frozen = rows(inputs)
    if executing:
        for path in ROLLING_INPUTS:
            need(frozen[path]["sha256"] == digest_file(root / path), "release.data_guard_rolling_tool_changed:" + path)
    return frozen[COLLECTOR]["sha256"]


def preflight_collector(root, plan, target_inputs):
    # Do not advance the only long-lived installation with the wrong collector.
    # Bind the same original input snapshot the target will have after commit.
    asset = next(row for row in plan["assets"] if row["name"] == "delta-manifest.json")
    _, manifest = bound_json(root, {"path": asset["path"], "sha256": plan["manifest_sha256"]},
                             areas=sources.RELEASE_AREAS, limit=gate.MANIFEST_LIMIT)
    need(gate._fields(manifest, build_id=plan["build_id"], version=plan["tag"][1:]), PUBLICATION)
    item = _member(manifest, "release-source-inputs.json")
    path, inputs = bound_json(root, {"path": str(target_inputs), "sha256": item["sha256"]},
                              areas=sources.RELEASE_AREAS, limit=16 << 20)
    need(path.name == item["path"] and path.stat().st_size == item["size_bytes"], PUBLICATION)
    return _collector(root, inputs, executing=True)


def _verify_switch(live, state, before, journal, intent, session):
    lane = live.lane
    install = lane.installation
    current, inactive = (lane.before[name + "_build_id"][:16] for name in ("active", "previous"))
    prior = gate._session(install, lane.before["session_id"])
    new_name = session.name
    need(gate._fields(before, selector=lane.before, pointer=lane.activation_pin,
                      installation=state["installation"], data=state["data"], namespace=state["namespace"])
         and new_name not in before["sessions"]
         and state["sessions"] == {**before["sessions"], new_name: directory_id(live.stamp(session))}
         and before["owner"] == live.file(prior / "owner.json", limit=65536, pin=True)
         and before["journal"] == live.file(prior / gate.JOURNAL, limit=2 << 20, pin=True,
                                             expected_sha=lane.sessions[0]["journal_sha256"])
         and set(before["slots"]) == {current, inactive} and state["slots"][current] == before["slots"][current]
         and before["slots"][current]["manifest"]["sha256"] == lane.source["manifest_sha256"]
         and gate._fields(intent["plan"]["inactive"], identity=before["slots"][inactive]["identity"],
                          manifest_sha256=before["slots"][inactive]["manifest"]["sha256"])
         and sha256(intent["plan"]["raw_active"].encode()).hexdigest() == lane.activation_pin["sha256"]
         and gate._fields(journal["recovery_point"], installation=state["installation"], data=state["data"],
                          session=directory_id(live.stamp(session)), previous_program=state["slots"][current]["identity"],
                          data_snapshot=directory_id(live.stamp(session / "old-data"))), COMMIT)
    gate.verify_retired(live, prior)
    for name in ("installer-result.json", "retention-intent.next.json", "retention-result.next.json"):
        live.absent(session / name)


def verify_commit(live, handoff, *, executing=False):
    """Prove the commit before allowing either post-upgrade cold launch."""
    lane = live.lane
    install = lane.installation
    path = gate._path(str(install))
    check = handoff["checkpoint"]
    state = gate.refusal_snapshot(live, install)
    selected = state["selector"]
    sid = selected["session_id"]
    session = gate._session(install, sid)
    journal = gate._live_json(live, session / gate.JOURNAL, 2 << 20, state["journal"]["sha256"])
    owner = gate.notebook_probe(lane.probe)[1]
    verify_handoff(handoff, install, lane.resource / "yichen.exe", live.helper, owner=owner,
                   expected_args=lane.expected_args, published_ns=lane.published_ns, committed_ms=journal["updated_at_ms"])
    prepared, controls = live.prepared("u-" + sid[:12])
    need(gate._fields(check, task_id=sid, controls=controls)
         and gate._fields(journal, request=prepared["request"])
         and journal.get("setup_archive_descriptor_sha256") is None
         and journal.get("p17_bootstrap") is None and journal.get("owner_validation") is None
         and journal["recovery_point"].get("local_023_to_024") is None and is_sha(journal["inventory_sha256"]), COMMIT)
    gate._committed(journal, lane.source, lane.target, path, path / "data", journal["inventory_sha256"], lane.before, selected)
    gate._live_owner(live, install, session, journal["request"], digest=state["owner"]["sha256"])
    need(gate.previous_commits(live, install, journal, lane.sessions) == lane.base_commit, COMMIT)
    gate.verify_flat_protection(live, install, lane.base_commit["activation"]["previous"], expected=lane.local_pins)
    prior = gate._session(install, lane.before["session_id"])
    saved = {"prior_journal": gate._live_json(live, prior / gate.JOURNAL, 2 << 20, lane.sessions[0]["journal_sha256"])}
    records = {key: state[key] for key in ("journal", "owner")}
    records["activation"] = state["pointer"]
    for key in ("retention_intent", "retention_result"):
        control = session / (key.replace("_", "-") + ".json")
        records[key] = live.file(control, limit=65536, pin=True)
        saved[key] = gate._live_json(live, control, 65536, records[key]["sha256"])
    gate._verify_retention(saved.__getitem__, prepared["retention_offer"], "full_slots", saved["prior_journal"], lane.before,
                           journal["recovery_point"], lane.source, lane.target, path, sid)
    _verify_switch(live, state, check["state"], journal, saved["retention_intent"], session)
    inventory = gate._live_json(live, session / gate.INVENTORY, gate.INVENTORY_LIMIT, journal["inventory_sha256"])
    need(gate._fields(inventory, schema_version=2, data_scope=gate.BACKUP_SCOPE)
         and gate._fields(inventory["inventory"], program=[], program_directories=[]), COMMIT)
    data = inventory["inventory"]["data"]
    items = {row["path"]: row for row in data}
    need(len(items) == len(data), COMMIT)
    for name, marker in lane.data_pins.items():
        need(gate._fields(items.get(name), **marker), COMMIT)
        gate._file_pin(live, install / "data" / name, marker, 1024**2)
    _check_samples(live, lane, session / "old-data")
    need(gate.read_resource_sample(live) == lane.reopened["resource_sample"], gate.RESOURCE)
    live.file(session / "candidate-manifest.json", limit=gate.MANIFEST_LIMIT, expected_sha=lane.target["manifest_sha256"])
    manifest = gate._live_json(live, lane.selected / gate.MANIFEST, gate.MANIFEST_LIMIT, lane.target["manifest_sha256"])
    need(gate._fields(manifest, version=lane.target["version"], build_id=lane.target["build_id"]), COMMIT)
    item = _member(manifest, "release-source-inputs.json")
    inputs = gate._live_json(live, lane.selected / item["path"], 16 << 20, item["sha256"])
    collector = _collector(live.workspace, inputs, executing=executing)
    image_pin = gate.desktop_image(live, lane.selected, manifest)
    return {"selection": selected, "records": records, "collector_sha256": collector,
            "sessions": [{"session_id": sid, "journal_sha256": records["journal"]["sha256"]}, *lane.sessions]}, items, image_pin


def prove(live, handoff, spec, write, reopen):
    lane = live.lane
    install = lane.installation
    committed, inventory, pin = verify_commit(live, handoff)
    owner = gate.notebook_probe(spec)[1]
    roots = lane.reopened["root_launch"]["roots"]
    previous = lane.reopened["root_launch"]["root_image_pin"]
    need(all(lane.probe[key] == spec[key] for key in ("person", "workspace", "original"))
         and all(gate._fields(row, image_pin=pin, resource_sample=lane.reopened["resource_sample"]) for row in (write, reopen))
         and handoff["job_drained_ns"] <= write["root_launch"]["parent"]["started_ns"]
         and reopen["root_launch"]["job_drained_ns"] <= time.time_ns()
         and previous == gate.desktop_image(live, install,
             gate._live_json(live, install / gate.MANIFEST, gate.MANIFEST_LIMIT, gate.W23_MANIFEST)), ERROR)
    verify_root_launch(write, reopen, installation=install, desktop_image=lane.selected / "yichen.exe",
                       roots=roots, root_pin=previous, root_manifest_sha256=gate.W23_MANIFEST,
                       activation_sha256=committed["records"]["activation"]["sha256"],
                       setup_exit=handoff["helper"], setup_exit_sha256=digest(handoff), exit_binding="handoff_sha256",
                       owner_digest=owner, prior_pid=handoff["desktop"]["pid"])
    session = gate._session(install, committed["selection"]["session_id"])
    gate.verify_notebook_transition(live, install, session, lane.target, committed["selection"], inventory, spec,
                                    digest(spec), write, reopen, handoff["helper"], committed["collector_sha256"],
                                    handoff["desktop"]["pid"])
    return {**lane.binding, **committed, "handoff": handoff, "notebook_probe": spec,
            "notebook_write": write, "notebook_reopen": reopen}


def verify_online(root, approval, delivery, plan, published, origin, ref):
    proof = _read_report(root, ref)
    lane = bind_lane(root, approval, delivery, plan, published, origin)
    need(gate._fields(proof, **lane.binding), ERROR)
    live = ReadOnlyOnline(root, lane)
    with live.pin_update_roots(), live.cold_writer():
        actual = prove(live, proof["handoff"], proof["notebook_probe"], proof["notebook_write"], proof["notebook_reopen"])
        need(canonical(proof) == canonical(actual), ERROR)
