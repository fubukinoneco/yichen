"""Admit reviewed real Setup rehearsal evidence; the native gate covers injected failures."""
from __future__ import annotations

import hashlib
import importlib
import json
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path, PureWindowsPath
import re
import sqlite3

from release_data_guard import HELPER, _member
from release_notebook_probe import ERROR as NOTEBOOK, NotebookReader
from release_provenance import canonical, digest, need
from release_setup_launch import ROOT_LAUNCH, verify_root_launch
from release_setup_live import ReadOnlySetup, directory_id, isolated_path, ordinary_name, same_stamp
from release_source_inputs import _decode_json, digest_file
from release_upgrade_sources import bound_json, is_sha, public_plan, scoped_path
from verify_internal_maintenance import _read_bound
from verify_internal_release_fresh import read_installer_diagnostic

KIND = "public_windows_setup_rehearsal"
LOCAL_026_KIND = "windows_local_setup_only"
LOCAL_026_VERIFIED = "local_setup_assets_verified_not_published"
LOCAL_026_COVERAGE = "release.026_original_q1_setup_coverage_required"
COMMITTED = "activated_without_data_migration"
SAME_CONTRACT = "whole_release_program_only_no_data_migration"
LOCAL_024 = "whole_release_program_only_reviewed_local_023_to_024"
LOCAL_026 = "whole_release_program_only_reviewed_local_026"
AFTER_ACTIVATION = "authenticated_local_notebook_v3_after_verified_owner_backup"
W22_BUILD = "d2440d51ad21e98fcf7d537fe70059d181fc21585da14c92552bb9189ae919d1"
W22_MANIFEST = "ebd87292c6b797e3afb9844a0db5cff9653b7deab99c5a9e91040ba2885ff140"
W23_BUILD = "c67bfdade9399a799bda7115653ca515fcc8fb74c75ee2e172431d4a5286bccf"
W23_MANIFEST = "83c835a9446df19d0d8f798562bb4b5f3fef2697d056317dc0f97dcc9d8c7e60"
BACKUP_SCOPE = "identity_browser_module_v2_and_component_webview_retained_v1"
BASE = {"before", "cold", "preview", "started", "result", "retained_result", "journal",
        "activation", "backup_inventory", "setup_started", "setup_exit", "setup_diagnostic",
        "notebook_probe", "notebook_write", "notebook_reopen"}
FULL = {"retention_intent", "retention_result", "before_refusal", "after_refusal", "refusal_diagnostic"}
PROTECTED = {"preserved_manifest", "preserved_journal", "preserved_inventory", "prior_owner", "prior_data_certificate"}
MANIFEST = "yichen-release-manifest.json"
JOURNAL = "maintenance-journal.json"
INVENTORY = "backup-inventory.json"
MANIFEST_LIMIT = 64 << 20
INVENTORY_LIMIT = 128 << 20
NOTEBOOK_LIMIT = 32 << 20
DIAGNOSTIC_LIMIT = 131072
REFUSAL = "release.rolling_upgrade_refusal_unproved"
ANCESTRY = "release.rolling_upgrade_protected_ancestry_unproved"
PRIOR_WARNING = "release.rolling_upgrade_prior_cleanup_warning_unproved"
DELIVERY = "release.delivered_predecessor_unproved"
# The only public gap is the withdrawn A25 followed by offline-only 026.
# The Q1 ID and source commit are from the closed public delivery record.
Q1_PUBLIC = {"release_id": 486164798, "tag": "v0.2.4", "source_commit": "13020ea2980127a12ebb2ad4a41d53ece8be6920"}
RESOURCE = "release.rolling_upgrade_resource_sample_unproved"
PROTECTED_LAYOUT = "release.rolling_upgrade_live_protected_archive_layout_unproved"
CASE_FIELDS = {"source_build_id", "scenario", "installation", "artifacts"}


def _fields(value, **fields):
    return isinstance(value, dict) and all(key in value and canonical(value[key]) == canonical(item)
                                           for key, item in fields.items())


def local_026_sources():
    archive = importlib.import_module("prepare-signed-update")
    return [{"version": "0.2.4", "build_id": archive.PUBLIC_024_BUILD, "manifest_sha256": archive.PUBLIC_024_MANIFEST},
            {"version": "0.2.5", "build_id": archive.PUBLIC_025_BUILD, "manifest_sha256": archive.PUBLIC_025_MANIFEST}]


def local_026_plan(plan):
    fields = {"schema_version", "kind", "tag", "candidate", "target", "setup_receipt", "notices_and_sources",
              "data_protection", "setup_from"}
    return (isinstance(plan, dict) and set(plan) == fields
            and _fields(plan, schema_version=1, kind=LOCAL_026_KIND, tag="v0.2.6", setup_from=local_026_sources())
            and _fields(plan["data_protection"], after_activation=AFTER_ACTIVATION)
            and _fields(plan["target"], version="0.2.6")
            and all(is_sha(plan["target"].get(key)) for key in ("build_id", "manifest_sha256", "dependency_lock_sha256")))


def _local_026_q1_cases(cases, *, error=LOCAL_026_COVERAGE):
    q1, _ = local_026_sources()
    scenarios = {"fresh", "upgraded", "protected_local_024"}
    need(isinstance(cases, list) and len(cases) == len(scenarios), error)
    by_scenario = {}
    for case in cases:
        need(_fields(case, source_build_id=q1["build_id"]) and set(case) == CASE_FIELDS
             and isinstance(case["scenario"], str) and case["scenario"] in scenarios
             and case["scenario"] not in by_scenario, error)
        by_scenario[case["scenario"]] = case
    return by_scenario


def _setup_case_summary(coverage):
    return [{"source_build_id": build, "scenario": scenario} for build, scenario in sorted(coverage)]


def _path(value):
    need(isinstance(value, str), "release.rolling_upgrade_path_unproved")
    path = PureWindowsPath(value.removeprefix("\\\\?\\"))
    need(path.is_absolute() and re.fullmatch(r"[A-Za-z]:", path.drive) is not None and ".." not in path.parts
         and all(":" not in part and not part.endswith((" ", ".")) for part in path.parts[1:]),
         "release.rolling_upgrade_path_unproved")
    return path


def _paths(value, **fields):
    return all(_path(value.get(key)) == expected for key, expected in fields.items())


def _resource(installation, selector):
    active = selector.get("active_build_id")
    return installation / ".r" / active[:16] if active else installation


def _session(installation, session):
    need(is_sha(session), "release.rolling_upgrade_session_unproved")
    return installation / ".yu" / f"u-{session}"


def _parked_program(session):
    return session / "old-program" / ".r" / W23_BUILD[:16]


def _flat_local_024(source, target, scenario):
    return (source["version"], target["version"], scenario) == ("0.2.4", "0.2.6", "upgraded")


def _selection(selector, installation, data):
    slots = [selector.get(key) for key in ("base_build_id", "active_build_id", "previous_build_id")]
    need(_fields(selector, schema_version=2)
         and all(key in selector for key in ("active_build_id", "previous_build_id"))
         and is_sha(slots[0]) and all(slot is None or is_sha(slot) for slot in slots[1:])
         and len({slot[:16] for slot in slots if slot is not None}) == sum(slot is not None for slot in slots)
         and (slots[2] is None or slots[1] is not None)
         and _paths(selector, installation_root=installation, data_root=data), "release.rolling_upgrade_selector_unproved")
    return slots


def _pid(value):
    return type(value) is int and 0 < value <= 2**32 - 1


def _marker(value):
    return (isinstance(value, dict) and set(value) == {"size_bytes", "sha256"} and is_sha(value["sha256"])
            and type(value["size_bytes"]) is int and 0 < value["size_bytes"] <= 1024**2)


def _data_pins(before):
    pins = before.get("pins")
    need(isinstance(pins, dict) and 2 <= len(pins) <= 32 and all(
        re.fullmatch(r"qa-setup-rehearsal/[A-Za-z0-9_.-]+", key)
        and ordinary_name(key.partition("/")[2]) and _marker(mark) for key, mark in pins.items()
    ) and len({key.casefold() for key in pins}) == len(pins),
         "release.rolling_upgrade_same_owner_or_data_unproved")
    return pins


def read_resource_sample(live):
    try:
        return live.resource_sample()
    except (OSError, ValueError) as error:
        raise ValueError(RESOURCE) from error


def _verify_resource_sample(live, get):
    actual = read_resource_sample(live)
    marker = {"size_bytes": actual["file"]["stamp"]["length"], "sha256": actual["file"]["sha256"]}
    need(all(_fields(get(name), resource_sample=actual) for name in ("setup_started", "notebook_write", "notebook_reopen"))
         and _fields(get("setup_exit"), resource_sample_after=actual)
         and all(_fields(get(name), resource=marker) for name in ("before", "cold")), RESOURCE)


def _owner_readback(row, build, installation, data, resource):
    need(_fields(row, schema_version=1, build_id=build["build_id"], manifest_sha256=build["manifest_sha256"],
                 normal_close_observed=True, pending_present=False)
         and _pid(row.get("desktop_pid")) and _paths(row, installation=installation)
         and _paths(row["selected"], image=resource / "yichen.exe", native_data_root=data)
         and row["selected"].get("pid") == row["desktop_pid"], "release.rolling_upgrade_cold_process_unproved")
    owner = row["owner"]
    need(_fields(owner, normal_native_owner_ready=True, notes_visible_manually_witnessed=True)
         and is_sha(owner.get("identity_digest")), "release.rolling_upgrade_owner_evidence_unproved")


def preflight_before(live, install, resource, source, observation):
    # Reject an incomplete baseline before launching the irreversible operation.
    raw = _read_bound(observation, 1024**2)
    before = _decode_json(raw)
    _owner_readback(before, source, _path(str(install)), _path(str(install / "data")), _path(str(resource)))
    pins = _data_pins(before)
    try:
        for name, marker in pins.items():
            _file_pin(live, install / "data" / name, marker, 1024**2)
    except (OSError, ValueError) as error:
        raise ValueError("release.rolling_upgrade_same_owner_or_data_unproved") from error
    resource_sample = read_resource_sample(live)
    stamp = resource_sample["file"]
    need(_fields(before, resource={"size_bytes": stamp["stamp"]["length"], "sha256": stamp["sha256"]}), RESOURCE)
    base_sha = before.get("base_manifest_sha256")
    need(is_sha(base_sha) and (install != resource or base_sha == source["manifest_sha256"]), ROOT_LAUNCH)
    desktop_image(live, install, _live_json(live, install / MANIFEST, MANIFEST_LIMIT, base_sha))
    return hashlib.sha256(raw).hexdigest(), resource_sample


def _wrapper_sequence(events, full, refusal_count=None):
    error = "release.rolling_upgrade_setup_wrapper_sequence_unproved"
    bound = preview = approved = started = finished = False
    for index, event in enumerate(events, 1):
        if index == refusal_count:
            need(preview and not approved and not started and event["mode"] == "update"
                 and event["stage"] == "update_retention_consent" and event["status"] == "cancelled", REFUSAL)
        if event["mode"] != "update":
            need(not bound, error)
            continue
        stage, status, helper_exit = (event[name] for name in ("stage", "status", "helper_exit"))
        if stage == "update_scope_bound":
            need(not bound and not preview and status == "passed" and helper_exit == ""
                 and event["code_source"] == "none" and event["error_code"] == "", error)
            bound = True
        elif stage == "update_preview_projection" and status in {"started", "passed"}:
            need(bound and not started, error)
            preview, approved = status == "passed", False
        elif stage == "update_retention_consent":
            need(full and preview and not started and status in {"passed", "cancelled"} and helper_exit == "", error)
            approved = status == "passed" and event["error_code"] == "" and event["code_source"] == "none"
        elif stage == "update_helper" and status == "started":
            need(preview and approved == full and not started and helper_exit == "", error)
            started = True
        elif stage == "update_result_projection" and status == "observed":
            need(started and not finished and helper_exit == "0" and event["error_code"] == ""
                 and event["code_source"] == "helper", error)
            finished = True
    need(finished, error)


def read_refusal_prefix(raw, path, pid):
    # Reuse the complete-ledger parser by ending a copy of the complete prefix.
    # The real final ledger must later start with the actual, unmodified prefix.
    try:
        count = len(re.findall(r"^\[event_[0-9]+\]\r?$", raw.decode("utf-16"), re.MULTILINE))
        need(raw.endswith(b"\n\x00") and 1 <= count <= 128 and len(raw) <= DIAGNOSTIC_LIMIT, REFUSAL)
        footer = f"[final]\r\nbusiness_exit=0\r\nevent_count={count}\r\ncomplete=true\r\n".encode("utf-16-le")
        events = read_installer_diagnostic(path, expected_pid=pid, expected_exit=0, expected_mode="update",
                                           pinned_raw=raw + footer)["events"]
        update = [event for event in events if event["mode"] == "update"]
        need(update and update[-1]["stage"] == "update_retention_consent" and update[-1]["status"] == "cancelled"
             and any(event["stage"] == "update_preview_projection" and event["status"] == "passed" for event in update)
             and not any(event["stage"] in {"update_helper", "update_result_projection"}
                         or (event["stage"] == "update_retention_consent" and event["status"] == "passed")
                         for event in update), REFUSAL)
        return count
    except (KeyError, ValueError) as error:
        raise ValueError(REFUSAL) from error


def refusal_snapshot(live, install):
    active = install / "active-release.json"
    selector_pin = live.file(active, limit=65536, pin=True)
    selector = _live_json(live, active, 65536, selector_pin["sha256"])
    base, current, prior = _selection(selector, _path(str(install)), _path(str(install / "data")))
    need(current and prior, REFUSAL)
    slots = install / ".r"
    names = {current[:16], prior[:16]}
    need(live.children(slots) == names, REFUSAL)
    namespace = install / ".yu"
    sessions = live.children(namespace)
    named = {entry for entry in sessions if entry.startswith("u-") and is_sha(entry[2:])}
    need(sessions == named | {"owner.json"} and f"u-{selector['session_id']}" in named, REFUSAL)
    for path in (active.with_suffix(".next.json"),
                 install / "data/system/maintenance-pending.json", install / "data/system/maintenance-pending.next.json"):
        live.absent(path)
    session = namespace / f"u-{selector['session_id']}"
    state = {"selector": selector, "pointer": selector_pin, "installation": directory_id(live.stamp(install)),
            "data": directory_id(live.stamp(install / "data")), "namespace": directory_id(live.stamp(namespace)),
            "slots": {name: {"identity": directory_id(live.stamp(slots / name)),
                             "manifest": live.file(slots / name / MANIFEST, limit=MANIFEST_LIMIT, pin=True)} for name in names},
            "sessions": {name: directory_id(live.stamp(namespace / name)) for name in named},
            "owner": live.file(session / "owner.json", limit=65536, pin=True),
            "journal": live.file(session / JOURNAL, limit=2 << 20, pin=True)}
    q1, a25 = local_026_sources()
    if (base, prior) == (W22_BUILD, W23_BUILD):
        state["local_protection"] = _local_pins(live, install, selector)
        journal = _live_json(live, session / JOURNAL, 2 << 20, state["journal"]["sha256"])
        warning = _prior_cleanup_warning(live, install, journal, state["local_protection"])
        if warning is not None:
            state["prior_cleanup_warning"] = warning
    elif (base, current, prior) == (W23_BUILD, a25["build_id"], q1["build_id"]):
        # The inactive Q1 slot may be retired, but NOT the older Q1 transaction
        # that backs up the flat W23. It is not the offer's backup session.
        journal = _live_json(live, session / JOURNAL, 2 << 20, state["journal"]["sha256"])
        state["local_protection"] = _local_pins(live, install, journal["activation"]["previous"])
    return state


def _verify_refusal(get, original, source, installation, refs, started, journal, diagnostic, prefix, events_path):
    before, declined = get("before_refusal"), get("after_refusal")
    observed_ns = declined.get("observed_ns")
    need(type(observed_ns) is int and type(before.get("observed_ns")) is int
         and 0 < before["observed_ns"] <= started["started_ns"] <= observed_ns < journal["updated_at_ms"] * 10**6
         and _fields(before, schema_version=1) and _fields(declined, schema_version=1, pid=started["pid"],
             diagnostic_sha256=hashlib.sha256(prefix).hexdigest(), state=before["state"])
         and _paths(before, installation=installation) and _paths(declined, installation=installation)
         and diagnostic.startswith(prefix), REFUSAL)
    state = before["state"]
    active, inactive = (original[key][:16] for key in ("active_build_id", "previous_build_id"))
    prior_session = f"u-{original['session_id']}"
    intent = get("retention_intent")["plan"]
    need(_fields(state, selector=original) and set(state["slots"]) == {active, inactive}
         and _fields(state["pointer"], sha256=hashlib.sha256(intent["raw_active"].encode("utf-8")).hexdigest())
         and _fields(state["slots"][active]["manifest"], sha256=source["manifest_sha256"])
         and _fields(intent["inactive"], identity=state["slots"][inactive]["identity"],
                     manifest_sha256=state["slots"][inactive]["manifest"]["sha256"])
         and _fields(state["journal"], sha256=refs["prior_journal"]["sha256"])
         and prior_session in state["sessions"] and f"u-{journal['request']['session_id']}" not in state["sessions"], REFUSAL)
    return read_refusal_prefix(prefix, events_path, started["pid"])


def _notebook_scope(person, workspace):
    need(is_sha(person) and isinstance(workspace, str) and re.fullmatch(r"[0-9a-f]{32}", workspace), NOTEBOOK)
    relative = f"identities/{person}/modules/notebook/{workspace}/notebook.sqlite3"
    return relative, digest({"person": person, "workspace": workspace})


def notebook_probe(spec):
    need(isinstance(spec, dict) and set(spec) == {"schema_version", "person", "workspace", "original", "added"}
         and _fields(spec, schema_version=2), NOTEBOOK)
    for key in ("original", "added"):
        row = spec[key]
        required = {"document_id", "operation_id"} | ({"creation_operation_id"} if key == "added" else set())
        need(isinstance(row, dict) and set(row) == required
             and all(isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9_.:-]{1,160}", value)
                     and value not in {".", ".."} for value in row.values()), NOTEBOOK)
    original, added = spec["original"], spec["added"]
    need(original["document_id"] != added["document_id"]
         and len({original["operation_id"], added["operation_id"], added["creation_operation_id"]}) == 3, NOTEBOOK)
    return _notebook_scope(spec["person"], spec["workspace"])


def discover_notebook_probe(live, data, person, workspace, original_title, added_title):
    relative, _ = _notebook_scope(person, workspace)
    need(original_title != added_title and all(isinstance(title, str) and re.fullmatch(r"QA Setup [a-zA-Z0-9 ._-]{1,96}", title)
                                               for title in (original_title, added_title)), NOTEBOOK)
    spec = {"schema_version": 2, "person": person, "workspace": workspace}
    try:
        with live.cold_sqlite(data / relative, limit=NOTEBOOK_LIMIT) as (db, _):
            reader = NotebookReader(db, spec)
            for key, title in (("original", original_title), ("added", added_title)):
                rows = db.execute(f"SELECT id,revision FROM {reader.documents} WHERE title=? LIMIT 2", (title,)).fetchall()
                need(len(rows) == 1, NOTEBOOK)
                doc_id, revision = rows[0]
                spec[key] = {"document_id": doc_id, "operation_id": reader.revision_op(doc_id, revision)}
                if key == "added":
                    need(type(revision) is int and revision > 1, NOTEBOOK)
                    spec[key]["creation_operation_id"] = reader.revision_op(doc_id, 1)
        notebook_probe(spec)
        return spec
    except (OSError, KeyError, ValueError, TypeError, AttributeError, sqlite3.Error) as error:
        raise ValueError(NOTEBOOK) from error


def _notebook_operation(reader, doc_id, op_id, revision):
    need(type(revision) is int and revision > 0 and reader.revision_op(doc_id, revision) == op_id, NOTEBOOK)
    fingerprint, result = reader.operation(op_id)
    document, receipt = result["document"], result["receipt"]
    timestamp = receipt["updated_at"]
    need(_fields(document, id=doc_id, revision=revision, updatedAt=timestamp)
         and _fields(receipt, document_id=doc_id, operation_id=op_id, revision=revision), NOTEBOOK)
    return document, {"revision": revision, "updated_at": timestamp, "document_sha256": digest(document),
                      "operation_sha256": digest(result), "fingerprint": fingerprint}


def _notebook_paged_body(document):
    need(document.get("kind", "paged") == "paged" and document.get("templateStamp") is None and document.get("pageUnit") is None,
         NOTEBOOK)
    main = document["content"]["main"]
    need(isinstance(main, list) and all(isinstance(part, dict) and part.get("type", "text") == "text"
                                       and isinstance(part.get("value"), str) for part in main), NOTEBOOK)
    return " ".join("".join(part["value"] for part in main).split())


def _notebook_row(reader, request, *, absent):
    doc_id, op_id = request["document_id"], request["operation_id"]
    creation_id = request.get("creation_operation_id")
    if absent:
        need(reader.db.execute(f"SELECT 1 FROM {reader.documents} WHERE id=?", (doc_id,)).fetchone() is None
             and reader.db.execute(f"SELECT 1 FROM {reader.tables['checkpoints']} WHERE document_id=? LIMIT 1",
                                   (doc_id,)).fetchone() is None
             and doc_id not in reader.document_ids and not {op_id, creation_id} & reader.history.keys(), NOTEBOOK)
        return None
    row = reader.db.execute(f"SELECT revision,updated_at,payload,title FROM {reader.documents}"
                            " WHERE id=? AND kind='paged' AND title LIKE 'QA Setup %'", (doc_id,)).fetchone()
    need(row is not None, NOTEBOOK)
    revision, timestamp, raw, title = row
    document, observed = _notebook_operation(reader, doc_id, op_id, revision)
    need(_fields(document, title=title, updatedAt=timestamp) and canonical(document) == canonical(_decode_json(raw.encode("utf-8"))),
         NOTEBOOK)
    body = _notebook_paged_body(document)
    need(any(char.isalnum() for char in body), NOTEBOOK)
    observed["main_text_sha256"] = hashlib.sha256(body.encode("utf-8")).hexdigest()
    if creation_id is not None:
        suffix = re.fullmatch(r"QA Setup ([a-zA-Z0-9][a-zA-Z0-9 ._-]{0,95})", title)
        need(revision >= 2 and suffix is not None and title == title.rstrip(), NOTEBOOK)
        created, creation = _notebook_operation(reader, doc_id, creation_id, 1)
        need(_fields(created, title=title) and _notebook_paged_body(created) == "", NOTEBOOK)
        need(body == f"After upgrading YiChen, I wrote and reopened this note. {suffix[1]}", NOTEBOOK)
        observed["creation"] = creation
    return observed


def read_notebook_probe(live, data, spec, *, baseline=False, expected=None):
    relative, _ = notebook_probe(spec)
    return _read_notebook(live, data / relative, spec, baseline=baseline, expected=expected)[0]


def _read_notebook(live, path, spec, *, baseline=False, expected=None):
    _, owner = notebook_probe(spec)
    try:
        with live.cold_sqlite(path, limit=NOTEBOOK_LIMIT, expected=expected) as (db, stamp):
            reader = NotebookReader(db, spec)
            contents = reader.snapshot()
            sample = {"owner_digest": owner, "database": {key: stamp[key] for key in ("volume", "id", "created")},
                      "store_version": reader.version, "history_sha256": reader.history_sha256,
                      "contents_sha256": digest(contents), "row_counts": {key: len(rows) for key, rows in contents["rows"].items()},
                      "original_packed": spec["original"]["operation_id"] in reader.packed_operations,
                      "original": _notebook_row(reader, spec["original"], absent=False),
                      "added": _notebook_row(reader, spec["added"], absent=baseline)}
            return sample, contents
    except (OSError, KeyError, ValueError, TypeError, AttributeError, sqlite3.Error) as error:
        raise ValueError(NOTEBOOK) from error


def _verify_notebook(live, install, session, get, refs, target, after, inventory):
    spec, write, reopened = (get(name) for name in ("notebook_probe", "notebook_write", "notebook_reopen"))
    _, owner = notebook_probe(spec)
    before, cold, setup = get("before"), get("cold"), get("setup_exit")
    need(cold["desktop_pid"] == reopened["pid"]
         and all(_fields(row["owner"], identity_digest=owner) for row in (before, cold)), NOTEBOOK)
    verify_notebook_transition(live, install, session, target, after, inventory, spec, refs["notebook_probe"]["sha256"],
                               write, reopened, setup, setup["collector_sha256"], before["desktop_pid"])


def verify_notebook_transition(live, install, session, target, after, inventory, spec, probe_sha, write, reopened,
                               boundary, collector_sha, prior_pid):
    relative, _ = notebook_probe(spec)
    target_image = _resource(_path(str(install)), after) / "yichen.exe"
    for row in (write, reopened):
        need(_fields(row, schema_version=2, exit_code=0, build_id=target["build_id"], collector_sha256=collector_sha,
                     manifest_sha256=target["manifest_sha256"], probe_sha256=probe_sha)
             and _paths(row, installation=_path(str(install)), image=target_image) and _pid(row.get("pid"))
             and type(row.get("started_ns")) is int and type(row.get("exited_ns")) is int, NOTEBOOK)
    need(0 < boundary["exited_ns"] <= write["started_ns"] < write["exited_ns"] <= reopened["started_ns"] < reopened["exited_ns"]
         and len({prior_pid, boundary["pid"], write["pid"], reopened["pid"]}) == 4, NOTEBOOK)
    pin = inventory.get(relative)
    need(_fields(pin, path=relative) and is_sha(pin.get("sha256")) and type(pin.get("size_bytes")) is int
         and 0 < pin["size_bytes"] <= NOTEBOOK_LIMIT, NOTEBOOK)
    original, old_contents = _read_notebook(live, session / "old-data" / relative, spec, baseline=True, expected=pin)
    current = install / "data" / relative
    actual, active_contents = _read_notebook(live, current, spec)
    # This rehearsal never edits or recovers old notes or drafts. A new note may
    # add rows, but no pre-existing row may change or disappear.
    need(original["store_version"] <= actual["store_version"]
         and old_contents["settings"] == active_contents["settings"]
         and all(rows.items() <= active_contents["rows"][role].items() for role, rows in old_contents["rows"].items())
         and old_contents["receipt_encoding"].items() <= active_contents["receipt_encoding"].items(), NOTEBOOK)
    if tuple(map(int, target["version"].split("."))) >= (0, 2, 6):
        # A tiny inline-only before/after sample would not exercise v3 readback.
        need(actual["store_version"] == 3 and actual["original_packed"], NOTEBOOK)
        if original["store_version"] != 3:
            retained, retained_contents = _read_notebook(live, current.parent / "pre-v3" / current.name, spec, baseline=True)
            need(retained["database"] not in (original["database"], actual["database"])
                 and retained["store_version"] == original["store_version"]
                 and retained["original"] == original["original"] and retained_contents == old_contents, NOTEBOOK)
        else:
            need(target["version"] != "0.2.6", NOTEBOOK)
    need(_fields(write, sample=actual) and _fields(reopened, sample=actual)
         and original["original"] == actual["original"], NOTEBOOK)
    try:
        def millis(row):
            timestamp = datetime.strptime(row["updated_at"], "%Y-%m-%dT%H:%M:%S.%fZ").replace(tzinfo=timezone.utc)
            return (timestamp - datetime(1970, 1, 1, tzinfo=timezone.utc)) // (datetime.resolution * 1000)
        added = actual["added"]
        need(write["started_ns"] // 10**6 <= millis(added["creation"]) <= millis(added) <= write["exited_ns"] // 10**6, NOTEBOOK)
    except (TypeError, ValueError) as error:
        raise ValueError(NOTEBOOK) from error


def _committed(journal, source, target, installation, data, inventory, before, after):
    request, point = journal["request"], journal["recovery_point"]
    session = request["session_id"]
    resource = _resource(installation, before)
    local = target["version"] == "0.2.6"
    if local:
        need(source in local_026_sources() and journal.get("owner_validation") is None
             and journal.get("p17_bootstrap") is None and point.get("local_023_to_024") is None
             and is_sha(journal.get("setup_archive_descriptor_sha256")), "release.026_local_setup_binding_required")
    need(_fields(journal, schema_version=3, phase=COMMITTED, error_code=None, inventory_sha256=inventory,
                 previous_version=source["version"], candidate_version=target["version"])
         and _fields(journal["activation"], previous=before, candidate=after)
         and _fields(journal["program_only_validation"], scope=LOCAL_026 if local else SAME_CONTRACT,
                     data_snapshot_unchanged=True, owner_contracts_unchanged=not local, authenticated_owner_readback_performed=False)
         and _fields(request, expected_build_id=target["build_id"])
         and _paths(request, installation_root=installation, data_root=data, backup_root=installation / ".yu",
                    program_root=resource)
         and _fields(point, schema_version=2, previous_manifest_sha256=source["manifest_sha256"],
                     candidate_manifest_sha256=target["manifest_sha256"])
         and _fields(after, session_id=session, base_build_id=before["base_build_id"], active_build_id=target["build_id"],
                     previous_build_id=before["active_build_id"]),
         "release.rolling_upgrade_committed_journal_unproved")
    return _session(installation, session)


def _verify_local_024(get, prior, program, preserved):
    point = prior["recovery_point"]
    need(_fields(prior, previous_version="0.2.3", candidate_version="0.2.4")
         and prior.get("p17_bootstrap") is None and point.get("local_023_to_024")
         and _fields(prior["program_only_validation"], scope=LOCAL_024, data_snapshot_unchanged=True)
         and _fields(point, schema_version=2, previous_manifest_sha256=W23_MANIFEST)
         and _paths(prior["request"], program_root=program)
         and _fields(get("preserved_manifest"), version="0.2.3", build_id=W23_BUILD)
         and _paths(get("cold"), preserved_program=preserved), "release.rolling_upgrade_local_024_point_not_preserved")


def _flat_prior(prior, selected, installation):
    q1 = local_026_sources()[0]
    data = installation / "data"
    earlier = prior["activation"]["previous"]
    need(_selection(selected, installation, data) == [W23_BUILD, q1["build_id"], None]
         and _selection(earlier, installation, data) == [W23_BUILD, None, None]
         and earlier["session_id"] == selected["session_id"]
         and _fields(prior, schema_version=3, phase=COMMITTED, error_code=None)
         and _fields(prior["activation"], candidate=selected)
         and _fields(prior["request"], session_id=selected["session_id"], expected_build_id=q1["build_id"])
         and _paths(prior["request"], installation_root=installation, data_root=data, backup_root=installation / ".yu")
         and _fields(prior["recovery_point"], previous_program_certificate_sha256=None, original_activation_json=None,
                     candidate_manifest_sha256=q1["manifest_sha256"])
         and prior["recovery_point"].get("retirement_approval_sha256") is None,
         "release.rolling_upgrade_flat_w23_to_q1_commit_required")


def _verify_retention(get, offer, scenario, prior, before, point, src, target, installation, session, *, warning=None):
    approval = point["retirement_approval_sha256"]
    intent, result = get("retention_intent"), get("retention_result")
    plan = intent["plan"]
    protected = scenario == "protected_local_024"
    want_outcome = "retained_protected" if protected else "retired"
    old_session = _session(installation, before["session_id"])
    inactive = installation / ".r" / before["previous_build_id"][:16]
    need(_fields(offer, confirmation_sha256=approval, backup_build_id=before["previous_build_id"],
                 backup_version=prior["previous_version"], removes_p17_recovery=False)
         and offer.get("preserves_local_023_to_024_recovery", False) is protected
         and is_sha(approval) and _paths(offer, backup_session=old_session, inactive_slot=inactive)
         and _fields(intent, schema_version=2, new_session_id=session, human_explicit_waiver=False)
         and _fields(plan, offer=offer, prior_request=prior["request"],
                     current_manifest_sha256=src["manifest_sha256"], candidate_build_id=target["build_id"],
                     candidate_manifest_sha256=target["manifest_sha256"])
         and canonical(_decode_json(plan["raw_active"].encode("utf-8"))) == canonical(before)
         and _paths(plan["inactive"], path=inactive)
         and _fields(result, schema_version=1, new_session_id=session, confirmation_sha256=approval,
                     outcome=want_outcome, error_code=None), "release.rolling_upgrade_retention_unproved")
    need(offer.get("preserves_unresolved_cleanup", False) is (protected and warning is not None)
         and (warning is None or (protected and isinstance(warning, dict) and is_sha(warning.get("prior_evidence_sha256"))
                                  and _fields(plan, prior_evidence_sha256=warning["prior_evidence_sha256"]))), PRIOR_WARNING)
    if protected:
        prior_point = prior["recovery_point"]
        _verify_local_024(get, prior, inactive, _parked_program(old_session))
        need(result.get("diagnostic") is None and before["previous_build_id"] == W23_BUILD
             and _fields(plan["inactive"], manifest_sha256=W23_MANIFEST, identity=prior_point["previous_program"])
             and plan.get("protected_backup_session") == prior_point["session"],
             "release.rolling_upgrade_local_024_point_not_preserved")
    else:
        need(plan.get("protected_backup_session") is None and not prior["recovery_point"].get("local_023_to_024"),
             "release.rolling_upgrade_protected_point_cannot_be_retired")
        need(_fields(plan["inactive"], manifest_sha256=prior["recovery_point"]["previous_manifest_sha256"]),
             "release.rolling_upgrade_retention_unproved")
    return want_outcome


def verify_retired(live, session):
    # Mirrors automatic_backup::COMPACT_RECORDS. "retired" cannot be
    # credited while even a partial payload or an unknown child remains.
    compact = {"owner.json", JOURNAL, "maintenance-journal.previous.json", "installer-result.json",
               "retention-intent.json", "retention-candidate.json", "retention-result.json"}
    need({"owner.json", JOURNAL} <= live.children(session) <= compact, "release.rolling_upgrade_retirement_incomplete")


def _live_json(live, path, limit, digest=None):
    return _decode_json(live.file(path, limit=limit, expected_sha=digest, capture=True))


def _file_pin(live, path, row, limit):
    need(isinstance(row, dict) and type(row.get("size_bytes")) is int
         and 0 < row["size_bytes"] <= limit and is_sha(row.get("sha256")),
         "release.rolling_upgrade_live_member_changed")
    live.file(path, limit=limit, expected_sha=row["sha256"], size=row["size_bytes"])


def _live_owner(live, installation, session, request, *, digest=None):
    namespace = installation / ".yu"
    owner = _live_json(live, namespace / "owner.json", 65536)
    record = _live_json(live, session / "owner.json", 65536, digest)
    need(_fields(owner, schema_version=1, kind="installer_temporary_backups") and
         _paths(owner, installation_root=_path(str(installation))) and
         same_stamp(owner["installation"], live.stamp(installation)) and
         same_stamp(owner["directory"], live.stamp(namespace)) and _fields(record, schema_version=1, request=request) and
         same_stamp(record["directory"], live.stamp(session)), "release.rolling_upgrade_live_owner_unproved")


def _verify_protected_archive(live, session):
    parked = _parked_program(session)
    slots, old_program = parked.parent, parked.parent.parent
    for name in (".r", "active-release.json", "active-release.next.json"):
        live.absent(session / name)
    # The short-slot startup contract requires a selector at old-program.
    # Nothing alongside .r is part of this retained program's authority.
    need(live.children(old_program) == {".r"} and live.children(slots) == {parked.name}, PROTECTED_LAYOUT)
    return {"path": str(parked), "old_program": directory_id(live.stamp(old_program)),
            "slots": directory_id(live.stamp(slots)), "slot": directory_id(live.stamp(parked))}


def _verify_anchored_archive(live, install, anchor):
    actual = _verify_protected_archive(live, _session(install, anchor["local_session_id"]))
    original = anchor["archive"]
    need(_paths(original, path=_path(actual["path"]))
         and _fields(original, **{key: actual[key] for key in ("old_program", "slots", "slot")}), ANCESTRY)
    return actual


def _verify_live_protected(live, install, get, refs, src, before, *, archive):
    prior = get("prior_journal")
    point, session_id = prior["recovery_point"], before["session_id"]
    binding = point["local_023_to_024"]
    session = _session(install, session_id)
    old_data = session / "old-data"
    private = session / "local-023-to-024-recovery"
    # A flat W23 is the root launcher, not a short slot. Its original Q1
    # transaction has neither an inactive-program certificate nor a relocation.
    if archive is None:
        program_root, program_id = install, directory_id(live.stamp(install))
        live.absent(session / "owned-previous-program.json")
        live.absent(session / "old-program")
    else:
        program_root, program_id = _parked_program(session), archive["slot"]
        need(_fields(get("retention_intent")["plan"], installation=point["installation"], data=point["data"]),
             "release.rolling_upgrade_live_protected_identity_unproved")
        program = _live_json(live, session / "owned-previous-program.json", INVENTORY_LIMIT,
                             point["previous_program_certificate_sha256"])
        need(is_sha(point["previous_program_certificate_sha256"])
             and _fields(program, schema_version=1, session_id=session_id, label="previous-program-reference"),
             "release.rolling_upgrade_live_owner_unproved")
        live.verify_tree(program_root, program["nodes"])
    need(_fields(point, installation=directory_id(live.stamp(install)), data=directory_id(live.stamp(install / "data")),
                 session=directory_id(live.stamp(session)), data_snapshot=directory_id(live.stamp(old_data)),
                 previous_program=program_id)
         and _fields(binding, schema_version=1, recovery_owner=directory_id(live.stamp(private)))
         and live.children(private) == {"yichen-updater.exe"}, "release.rolling_upgrade_live_protected_identity_unproved")
    live.absent(install / ".r" / W23_BUILD[:16])
    live.file(session / INVENTORY, limit=INVENTORY_LIMIT, expected_sha=refs["preserved_inventory"]["sha256"])
    live.file(program_root / MANIFEST, limit=MANIFEST_LIMIT, expected_sha=W23_MANIFEST)
    prior_candidate = _live_json(live, session / "candidate-manifest.json", MANIFEST_LIMIT, src["manifest_sha256"])
    helper = _member(prior_candidate, HELPER)
    need(_fields(binding, helper_sha256=helper["sha256"]),
         "release.rolling_upgrade_live_protected_identity_unproved")
    _file_pin(live, private / "yichen-updater.exe", helper, 128 << 20)

    saved = _live_json(live, session / "owned-old-data.json", INVENTORY_LIMIT, refs["prior_data_certificate"]["sha256"])
    need(_fields(saved, schema_version=1, session_id=session_id, label="old-data"), "release.rolling_upgrade_live_owner_unproved")
    live.verify_tree(old_data, saved["nodes"])
    old_inventory = get("preserved_inventory")
    need(_fields(old_inventory, schema_version=2, data_scope=BACKUP_SCOPE), "release.rolling_upgrade_live_owner_unproved")
    members = old_inventory["inventory"]
    files = {row["path"]: row for row in members["data"]}
    need(len(files) == len(members["data"]) and _fields(members, program=[], program_directories=[])
         and {name for name, stamp in saved["nodes"].items() if name and stamp["directory"]} == set(members["data_directories"])
         and {name: stamp["length"] for name, stamp in saved["nodes"].items() if not stamp["directory"]}
         == {name: row["size_bytes"] for name, row in files.items()}, "release.rolling_upgrade_live_owner_unproved")
    _verify_parked_executables(live, program_root, get("preserved_manifest"))
    pg = "postgres/cluster/PG_VERSION"
    _file_pin(live, old_data.joinpath(*pg.split("/")), files.get(pg), 4096)


def _local_files(local, *, flat):
    files = {
        "local_journal": (local / JOURNAL, 2 << 20),
        "local_owner": (local / "owner.json", 65536),
        "local_inventory": (local / INVENTORY, INVENTORY_LIMIT),
        "local_data_certificate": (local / "owned-old-data.json", INVENTORY_LIMIT),
        "local_candidate_manifest": (local / "candidate-manifest.json", MANIFEST_LIMIT),
    }
    if not flat:
        files["local_program_certificate"] = (local / "owned-previous-program.json", INVENTORY_LIMIT)
    return files


def _local_pins(live, install, selected):
    local = _session(install, selected["session_id"])
    files = _local_files(local, flat=selected["previous_build_id"] is None)
    files["private_helper"] = (local / "local-023-to-024-recovery/yichen-updater.exe", 128 << 20)
    files["pg_version"] = (local / "old-data/postgres/cluster/PG_VERSION", 4096)
    return {name: live.file(path, limit=limit, pin=True) for name, (path, limit) in files.items()}


def _warning_evidence_digest(pins, controls):
    # Match automatic_backup::retained_source and retention::warning_digest.
    # Serde serializes these structs in field order, not alphabetically.
    fields = ("volume", "id", "created", "directory", "length", "written", "changed", "attributes")
    source_controls = ((INVENTORY, "local_inventory"), ("owned-old-data.json", "local_data_certificate"),
                       ("candidate-manifest.json", "local_candidate_manifest"),
                       ("owned-previous-program.json", "local_program_certificate"))
    metadata = json.dumps([[name, {field: pins[key]["stamp"][field] for field in fields}]
                           for name, key in source_controls], separators=(",", ":")).encode("ascii")
    prior = hashlib.sha256(b"yichen.backup-retention-prior-metadata.v2\0"
                           + bytes.fromhex(pins["local_journal"]["sha256"])
                           + bytes.fromhex(pins["local_owner"]["sha256"]) + metadata).hexdigest()
    warning = hashlib.sha256(b"yichen.backup-retention-warning-evidence.v1\0" + b"".join(
        bytes.fromhex(controls[name]["sha256"]) for name in
        ("retention-intent.json", "retention-result.json", "retention-result.next.json") if name in controls)).hexdigest()
    return hashlib.sha256(b"yichen.backup-retention-prior-warning.v1\0" + (prior + warning).encode("ascii")).hexdigest()


def _prior_cleanup_warning(live, install, prior, pins):
    """Observe a Q1 transaction's own abandoned cleanup, not the new retirement."""
    request, point = prior["request"], prior["recovery_point"]
    session = _session(install, request["session_id"])
    approval = point.get("retirement_approval_sha256")
    intent_name, result_name, next_name = "retention-intent.json", "retention-result.json", "retention-result.next.json"
    trace = session / "retiring-slot"
    names = live.children(session)
    need("retention-intent.next.json" not in names, PRIOR_WARNING)
    if approval is None:
        need(not {intent_name, result_name, next_name, trace.name} & names, PRIOR_WARNING)
        return None
    need(is_sha(approval) and {intent_name, result_name} <= names, PRIOR_WARNING)
    controls = {name: live.file(session / name, limit=65536, pin=True) for name in (intent_name, result_name)}
    intent, result = (_live_json(live, session / name, 65536, controls[name]["sha256"]) for name in (intent_name, result_name))
    need(_fields(intent, schema_version=2, new_session_id=request["session_id"])
         and isinstance(intent.get("plan"), dict)
         and _fields(result, schema_version=1, new_session_id=request["session_id"], confirmation_sha256=approval)
         and _fields(intent["plan"].get("offer"), confirmation_sha256=approval), PRIOR_WARNING)
    if _fields(result, outcome="retired", error_code=None):
        need(next_name not in names and trace.name not in names, PRIOR_WARNING)
        return None

    installation, data = _path(str(install)), _path(str(install / "data"))
    earlier = prior["activation"]["previous"]
    _, w23, old_build = _selection(earlier, installation, data)
    older = _session(install, earlier["session_id"])
    need(w23 == W23_BUILD and old_build and is_sha(point.get("previous_program_certificate_sha256"))
         and prior.get("root_handoff") is None and point.get("local_023_to_024"), PRIOR_WARNING)
    plan = intent["plan"]
    offer, inactive = plan["offer"], plan["inactive"]
    slot = installation / ".r" / old_build[:16]
    need(_fields(result, outcome="retained_warning", error_code="maintenance.retention_prior_cleanup_incomplete")
         and _fields(intent, human_explicit_waiver=False)
         and _fields(offer, backup_build_id=old_build, backup_version="0.2.2", removes_p17_recovery=False)
         and _paths(offer, backup_session=_path(str(older)), inactive_slot=slot)
         and offer.get("preserves_local_023_to_024_recovery", False) is False
         and offer.get("preserves_unresolved_cleanup", False) is False
         and plan.get("protected_backup_session") is None
         and _fields(plan, candidate_build_id=request["expected_build_id"],
                     candidate_manifest_sha256=point["candidate_manifest_sha256"],
                     current_manifest_sha256=point["previous_manifest_sha256"],
                     installation=point["installation"], data=point["data"], raw_active=point["original_activation_json"])
         and canonical(_decode_json(plan["raw_active"].encode("utf-8"))) == canonical(earlier)
         and isinstance(inactive, dict) and is_sha(inactive.get("manifest_sha256")) and _paths(inactive, path=slot)
         and _fields(plan["prior_request"], session_id=earlier["session_id"], expected_build_id=w23)
         and _paths(plan["prior_request"], installation_root=installation, data_root=data,
                    backup_root=installation / ".yu", program_root=slot), PRIOR_WARNING)
    if next_name in names:
        need(_fields(result.get("diagnostic"), phase="verify_committed_selection",
                     error_code="maintenance.retention_cleanup_unconfirmed"), PRIOR_WARNING)
        controls[next_name] = live.file(session / next_name, limit=65536, pin=True, allow_empty=True)
    _live_owner(live, install, older, plan["prior_request"])
    parked = None
    if trace.name in names:
        stamp = live.stamp(trace)
        need(_fields(inactive, identity=directory_id(stamp)), PRIOR_WARNING)
        manifest = (live.file(trace / MANIFEST, limit=MANIFEST_LIMIT, expected_sha=inactive["manifest_sha256"], pin=True)
                    if MANIFEST in live.children(trace) else None)
        parked = {"stamp": stamp, "manifest": manifest}
    return {"controls": controls, "retiring_slot": parked, "older_backup": live.stamp(older),
            "prior_evidence_sha256": _warning_evidence_digest(pins, controls)}


def verify_flat_protection(live, install, selected, *, expected=None):
    pins = _local_pins(live, install, selected)
    need(expected is None or canonical(pins) == canonical(expected), ANCESTRY)
    local = _session(install, selected["session_id"])
    prior = _live_json(live, local / JOURNAL, 2 << 20, pins["local_journal"]["sha256"])
    installation = _path(str(install))
    _flat_prior(prior, selected, installation)
    _live_owner(live, install, local, prior["request"], digest=pins["local_owner"]["sha256"])
    need(_fields(pins["local_inventory"], sha256=prior["inventory_sha256"]), ANCESTRY)
    saved = {"prior_journal": prior, "cold": {"preserved_program": str(install)},
             "preserved_manifest": _live_json(live, install / MANIFEST, MANIFEST_LIMIT, W23_MANIFEST),
             "preserved_inventory": _live_json(live, local / INVENTORY, INVENTORY_LIMIT, prior["inventory_sha256"])}
    _verify_local_024(saved.__getitem__, prior, installation, installation)
    _verify_live_protected(live, install, saved.__getitem__, {
        "preserved_inventory": pins["local_inventory"], "prior_data_certificate": pins["local_data_certificate"]},
        local_026_sources()[0], selected, archive=None)
    return pins


def _protected_origin_files(install, committed_id, local_id):
    for session_id in (committed_id, local_id):
        need(is_sha(session_id), ANCESTRY)
    committed, local = (_session(install, sid) for sid in (committed_id, local_id))
    return {
        "committed_journal": (committed / JOURNAL, 2 << 20),
        "committed_owner": (committed / "owner.json", 65536),
        "retention_intent": (committed / "retention-intent.json", 65536),
        "retention_result": (committed / "retention-result.json", 65536),
        **_local_files(local, flat=False),
        "parked_manifest": (_parked_program(local) / MANIFEST, MANIFEST_LIMIT),
    }


def _record_protected_origin(live, install, before, after, archive, *, warning=None):
    # Only returned after the first 026 case verifies on the actual install.
    files = _protected_origin_files(install, after["session_id"], before["session_id"])
    origin = {"schema_version": 2, "installation": str(install), "committed_session_id": after["session_id"],
              "local_session_id": before["session_id"], "archive": archive,
              "records": {name: live.file(path, limit=limit, pin=True) for name, (path, limit) in files.items()}}
    if warning is not None:
        origin["prior_cleanup_warning"] = warning
    return origin


def _local_delivery(root, reference, *, online=False):
    need(isinstance(reference, dict) and set(reference) == {"approved_plan", "offline_verification"}, ANCESTRY)
    approval_path, approval = bound_json(root, reference["approved_plan"])
    report_path, report = bound_json(root, reference["offline_verification"], limit=2 << 20)
    need(approval_path.name == "approved.json" and report_path != approval_path
         and local_026_plan(approval)
         and _fields(report, schema_version=1, status=LOCAL_026_VERIFIED, tag="v0.2.6", target=approval["target"],
                     setup_from=approval["setup_from"], plan_sha256=reference["approved_plan"]["sha256"]), ANCESTRY)
    review = approval["data_protection"]
    rehearsal_ref = review["setup_rehearsal"]
    rehearsal_path, rehearsal = bound_json(root, rehearsal_ref)
    protection = report["data_protection"]
    need(_fields(protection, after_activation=AFTER_ACTIVATION), ANCESTRY)
    target = rehearsal["target"]
    need(rehearsal_path not in {approval_path, report_path} and _fields(rehearsal, schema_version=2, kind=KIND)
         and _fields(target, version="0.2.6") and all(is_sha(target[key]) for key in ("build_id", "manifest_sha256"))
         and _fields(report["target"], **target) and _fields(protection, setup_rehearsal_sha256=rehearsal_ref["sha256"])
         and _fields(report, setup_descriptor_sha256=rehearsal["setup_descriptor_sha256"])
         and [asset.get("sha256") for asset in report["local_assets"] if _fields(asset, role="setup_executable")]
             == [rehearsal["setup_sha256"]],
         ANCESTRY)
    # Do not let an earlier coverage policy or a single carried lane stand in
    # for the full local delivery. The two compatibility reviews are separate.
    cases = _local_026_q1_cases(rehearsal["cases"], error=ANCESTRY)
    readers = review.get("source_readers")
    need(isinstance(readers, dict) and set(readers) == {"path", "sha256"} and is_sha(readers["sha256"])
         and _fields(protection, source_readers_sha256=readers["sha256"],
                     reviewed_codec_build_ids=sorted(source["build_id"] for source in approval["setup_from"]),
                     setup_cases=_setup_case_summary((case["source_build_id"], scenario) for scenario, case in cases.items())),
         ANCESTRY)
    installations = {scenario: _path(case["installation"]) for scenario, case in cases.items()}
    need(len(set(installations.values())) == len(installations)
         and _fields(protection.get("protected_origin"), schema_version=2)
         and _paths(protection["protected_origin"], installation=installations["protected_local_024"])
         and _fields(protection.get("online_origin"), schema_version=1)
         and _paths(protection["online_origin"], installation=installations["upgraded"]), ANCESTRY)
    return target, protection["online_origin" if online else "protected_origin"], rehearsal


def _origin_pins(reference):
    names = ("approved_plan", "offline_verification")
    need(set(reference) == set(names) and all(is_sha(reference[name]["sha256"]) for name in names), DELIVERY)
    return tuple(reference[name]["sha256"] for name in names)


@dataclass(frozen=True)
class DeliveredSource:
    """The exact shipped program and last committed step of the long-lived rehearsal."""
    identity: dict
    latest: dict
    journal_sha256: str
    origin_pins: tuple[str, str]
    prior_sessions: list
    machine_history: list

    def require_continuation(self, history):
        # A new chain with the right version strings is not the chain we signed off.
        rows = history["sessions"]
        need(_origin_pins(history["origin"]) == self.origin_pins and isinstance(rows, list)
             and rows and _fields(rows[0], journal_sha256=self.journal_sha256)
             and canonical(rows[1:]) == canonical(self.prior_sessions), DELIVERY)


def public_approval(root, reference):
    """Bind a promotion. A promotion by itself is not a successful online upgrade."""
    publisher = importlib.import_module("publish-private-github-release")
    need(set(reference) == {"approved_plan", "published_receipt"}, DELIVERY)
    plan_path, plan = public_plan(root, reference["approved_plan"])
    receipt_path, published = bound_json(root, reference["published_receipt"])
    tag = plan["tag"]
    need(receipt_path.name == "published-receipt.json" and receipt_path != plan_path
         and _fields(plan, schema_version=4, kind="application", repository=publisher.REPOSITORY,
                     repository_id=publisher.REPOSITORY_ID)
         and publisher.APPLICATION_TAG.fullmatch(tag) and tuple(map(int, tag[1:].split("."))) > (0, 2, 6)
         and re.fullmatch("[0-9a-f]{40}", plan["source_commit"])
         and isinstance(plan["source_build_ids"], list) and len(plan["source_build_ids"]) == 1
         and is_sha(plan["source_build_ids"][0]) and is_sha(plan["build_id"]) and is_sha(plan["manifest_sha256"])
         and _fields(published, schema_version=1, kind="application", repository_id=publisher.REPOSITORY_ID,
                     tag=tag, source_commit=plan["source_commit"], public_predecessor=plan["expected_latest_public"],
                     status="published_public_verified", plan_sha256=reference["approved_plan"]["sha256"])
         and publisher.integer(published["release_id"], 2**53 - 1) and is_sha(published.get("published_release_sha256")), DELIVERY)
    # A draft, a source tag and a newly packed build of the same commit are not
    # evidence of delivery. Cross-check the public machine asset bindings too.
    assets = {item["name"]: item for item in plan["assets"]}
    need(len(assets) == len(plan["assets"]) and (publisher.MACHINE_CONTROLS | publisher.DELTA_CONTROLS) <= assets.keys()
         and assets["delta-manifest.json"]["sha256"] == plan["manifest_sha256"], DELIVERY)
    for name, asset in assets.items():
        need(is_sha(asset["sha256"]) and publisher.integer(asset["size_bytes"], publisher.MAX_ASSET), DELIVERY)
        publisher.asset_binding(published["assets"][name], asset)
    identity = {"version": tag[1:], "build_id": plan["build_id"], "manifest_sha256": plan["manifest_sha256"]}
    latest = {key: published[key] for key in ("tag", "release_id", "source_commit")}
    _, rehearsal = bound_json(root, plan["data_protection"]["setup_rehearsal"])
    need(_fields(rehearsal, schema_version=2, kind=KIND, target=identity), DELIVERY)
    lanes = [case["artifacts"] for case in rehearsal["cases"]
             if _fields(case, scenario="full_slots", source_build_id=plan["source_build_ids"][0])]
    need(len(lanes) == 1 and is_sha(lanes[0]["journal"]["sha256"]), DELIVERY)
    _, history = bound_json(root, lanes[0]["protected_history"])
    publisher.validate_machine_history(published["machine_history"], plan["expected_latest_public"])
    chain = [*published["machine_history"], {"tag": tag, "release_id": published["release_id"],
             "assets_sha256": publisher.machine_fingerprint(list(published["assets"].values()))}]
    publisher.validate_machine_history(chain, latest)
    need(_fields(history, schema_version=2) and isinstance(history["sessions"], list)
         and len(history["sessions"]) == len(chain), DELIVERY)
    delivery = DeliveredSource(identity, latest, lanes[0]["journal"]["sha256"],
                               _origin_pins(history["origin"]), history["sessions"], chain)
    return delivery, plan, published, history["origin"]


def delivered_source(root, reference):
    """Admit only the last delivery, not a tag, a draft or a successful Setup alone."""
    need(isinstance(reference, dict), DELIVERY)
    if "offline_verification" not in reference:
        from release_online_upgrade import verify_online
        need(set(reference) == {"approved_plan", "published_receipt", "online_rehearsal"}, DELIVERY)
        approval = {key: reference[key] for key in ("approved_plan", "published_receipt")}
        delivery, plan, published, origin = public_approval(root, approval)
        verify_online(root, approval, delivery, plan, published, origin, reference["online_rehearsal"])
        return delivery
    target, anchor, rehearsal = _local_delivery(root, reference)
    archive = importlib.import_module("prepare-signed-update")
    cases = [case for case in rehearsal["cases"]
             if _fields(case, scenario="protected_local_024", source_build_id=archive.PUBLIC_024_BUILD)]
    journal = anchor["records"]["committed_journal"]["sha256"]
    need(len(cases) == 1 and is_sha(journal) and _fields(anchor, schema_version=2)
         and _paths(cases[0], installation=_path(anchor["installation"]))
         and _fields(cases[0]["artifacts"]["journal"], sha256=journal), DELIVERY)
    return DeliveredSource(target, Q1_PUBLIC, journal, _origin_pins(reference), [], [])


def _read_protected_origin(root, install, reference):
    target, anchor, rehearsal = _local_delivery(root, reference)
    archive = importlib.import_module("prepare-signed-update")
    installation = _path(str(install))
    cases = [case for case in rehearsal["cases"] if _fields(case, scenario="protected_local_024", source_build_id=archive.PUBLIC_024_BUILD)
             and _paths(case, installation=installation)]
    need(len(cases) == 1, ANCESTRY)
    artifacts = cases[0]["artifacts"]
    need(_fields(anchor, schema_version=2) and _paths(anchor, installation=installation), ANCESTRY)
    files = _protected_origin_files(install, anchor["committed_session_id"], anchor["local_session_id"])
    parked = _parked_program(_session(installation, anchor["local_session_id"]))
    archive_pin = anchor["archive"]
    _, cold = bound_json(root, artifacts["cold"])
    need(isinstance(archive_pin, dict) and set(archive_pin) == {"path", "old_program", "slots", "slot"}
         and _paths(archive_pin, path=parked) and _paths(cold, preserved_program=parked), ANCESTRY)
    if "prior_cleanup_warning" in anchor:
        _, refusal = bound_json(root, artifacts["before_refusal"], limit=1024**2)
        need(_paths(refusal, installation=installation)
             and _fields(refusal["state"], prior_cleanup_warning=anchor["prior_cleanup_warning"]), ANCESTRY)
    records = anchor["records"]
    need(isinstance(records, dict) and set(records) == set(files)
         and all(isinstance(pin, dict) and set(pin) == {"sha256", "stamp"} and is_sha(pin["sha256"]) for pin in records.values()), ANCESTRY)
    paired = {"committed_journal": "journal", "local_journal": "preserved_journal", "local_owner": "prior_owner",
              "local_data_certificate": "prior_data_certificate", "local_inventory": "preserved_inventory",
              "parked_manifest": "preserved_manifest", "retention_intent": "retention_intent", "retention_result": "retention_result"}
    need(all(_fields(records[record], sha256=artifacts[artifact]["sha256"]) for record, artifact in paired.items())
         and _fields(records["local_candidate_manifest"], sha256=archive.PUBLIC_024_MANIFEST)
         and _fields(records["parked_manifest"], sha256=W23_MANIFEST), ANCESTRY)
    return target, anchor, files


def walk_commits(live, install, rows, *, selected, version, manifest, through_ms, exclude=None):
    # Ordinary payloads rotate; their original compact commits must remain.
    need(isinstance(rows, list) and 1 <= len(rows) <= 512, ANCESTRY)
    installation, data = _path(str(install)), _path(str(install / "data"))
    seen = {exclude}
    for row in rows:
        build = _selection(selected, installation, data)[1]
        need(isinstance(row, dict) and set(row) == {"session_id", "journal_sha256"}
             and _fields(row, session_id=selected["session_id"]) and is_sha(row["journal_sha256"])
             and selected["session_id"] not in seen and build, ANCESTRY)
        seen.add(selected["session_id"])
        session = install / ".yu" / f"u-{selected['session_id']}"
        journal = _live_json(live, session / JOURNAL, 2 << 20, row["journal_sha256"])
        request, point = journal["request"], journal["recovery_point"]
        before = journal["activation"]["previous"]
        _selection(before, installation, data)
        need(_fields(journal, schema_version=3, phase=COMMITTED, error_code=None, candidate_version=version)
             and _fields(journal["activation"], candidate=selected) and _fields(request, session_id=row["session_id"], expected_build_id=build)
             and _fields(selected, previous_build_id=before["active_build_id"], base_build_id=before["base_build_id"])
             and _paths(request, installation_root=installation, data_root=data, backup_root=installation / ".yu",
                        program_root=_resource(installation, before))
             and _fields(point, schema_version=2, candidate_manifest_sha256=manifest)
             and type(journal.get("updated_at_ms")) is int and 0 < journal["updated_at_ms"] <= through_ms, ANCESTRY)
        _live_owner(live, install, session, request)
        selected, version, manifest, through_ms = before, journal["previous_version"], point["previous_manifest_sha256"], journal["updated_at_ms"]
    return journal


def previous_commits(live, install, child, rows):
    return walk_commits(live, install, rows, selected=child["activation"]["previous"],
                        version=child["previous_version"], manifest=child["recovery_point"]["previous_manifest_sha256"],
                        through_ms=child["updated_at_ms"], exclude=child["request"]["session_id"])


def _verify_carried_protection(root, live, install, history, child):
    need(isinstance(history, dict) and set(history) == {"schema_version", "origin", "sessions"}
         and _fields(history, schema_version=2), ANCESTRY)
    rows = history["sessions"]
    target, anchor, pinned_files = _read_protected_origin(root, install, history["origin"])
    records = anchor["records"]
    installation, data = _path(str(install)), _path(str(install / "data"))
    child = previous_commits(live, install, child, rows)
    session = _session(install, child["request"]["session_id"])
    request, point, before = child["request"], child["recovery_point"], child["activation"]["previous"]
    archive = importlib.import_module("prepare-signed-update")
    source = {"version": "0.2.4", "build_id": archive.PUBLIC_024_BUILD, "manifest_sha256": archive.PUBLIC_024_MANIFEST}
    need(_fields(child, previous_version="0.2.4", candidate_version="0.2.6")
         and _fields(before, active_build_id=source["build_id"], previous_build_id=W23_BUILD)
         and _fields(point, previous_manifest_sha256=source["manifest_sha256"])
         and _fields(anchor, committed_session_id=request["session_id"], local_session_id=before["session_id"])
         and _fields(request, expected_build_id=target["build_id"]) and _fields(point, candidate_manifest_sha256=target["manifest_sha256"])
         and rows[-1]["journal_sha256"] == records["committed_journal"]["sha256"]
         and _fields(child["program_only_validation"], scope=LOCAL_026, data_snapshot_unchanged=True,
                     owner_contracts_unchanged=False, authenticated_owner_readback_performed=False), ANCESTRY)
    local = _session(install, before["session_id"])
    archive_pin = _verify_anchored_archive(live, install, anchor)
    for name, (path, limit) in pinned_files.items():
        need(_fields(records[name], **live.file(path, limit=limit, pin=True, expected_sha=records[name]["sha256"])), ANCESTRY)
    prior = _live_json(live, local / JOURNAL, 2 << 20, records["local_journal"]["sha256"])
    need(_fields(prior, schema_version=3, phase=COMMITTED, error_code=None)
         and _fields(prior["activation"], candidate=before)
         and _fields(prior["request"], expected_build_id=source["build_id"], session_id=before["session_id"])
         and _fields(prior["recovery_point"], candidate_manifest_sha256=source["manifest_sha256"])
         and _paths(prior["request"], installation_root=installation, data_root=data, backup_root=installation / ".yu")
         and type(prior.get("updated_at_ms")) is int and 0 < prior["updated_at_ms"] <= child["updated_at_ms"], ANCESTRY)
    _live_owner(live, install, local, prior["request"])
    live.absent(session / "retention-result.next.json")
    live.absent(session / "retention-intent.next.json")
    warning = _prior_cleanup_warning(live, install, prior, records)
    need(canonical(warning) == canonical(anchor.get("prior_cleanup_warning")), ANCESTRY)
    intent = _live_json(live, session / "retention-intent.json", 65536, records["retention_intent"]["sha256"])
    result = _live_json(live, session / "retention-result.json", 65536, records["retention_result"]["sha256"])
    parked = _parked_program(local)
    saved = {"prior_journal": prior, "retention_intent": intent, "retention_result": result,
             "cold": {"preserved_program": str(parked)},
             "preserved_manifest": _live_json(live, parked / MANIFEST, MANIFEST_LIMIT, W23_MANIFEST),
             "preserved_inventory": _live_json(live, local / INVENTORY, INVENTORY_LIMIT, prior["inventory_sha256"])}
    _verify_retention(saved.__getitem__, intent["plan"]["offer"], "protected_local_024", prior, before, point,
                      source, target, installation, child["request"]["session_id"], warning=warning)
    _verify_live_protected(live, install, saved.__getitem__, {
        "preserved_inventory": {"sha256": prior["inventory_sha256"]},
        "prior_data_certificate": records["local_data_certificate"]}, source, before, archive=archive_pin)


def _verify_parked_executables(live, parked, manifest):
    archive = importlib.import_module("prepare-signed-update")
    for name, limit in (("yichen.exe", archive.MAX_ASSET), (HELPER, 128 << 20)):
        _file_pin(live, parked.joinpath(*name.split("/")), _member(manifest, name), limit)


def desktop_image(live, resource, manifest):
    executable = _member(manifest, "yichen.exe")
    limit = importlib.import_module("prepare-signed-update").MAX_ASSET
    need(is_sha(executable.get("sha256")) and type(executable.get("size_bytes")) is int, NOTEBOOK)
    return live.file(resource / "yichen.exe", limit=limit, pin=True,
                     expected_sha=executable["sha256"], size=executable["size_bytes"])


def _verify_root_launch(live, install, get, refs, src, before, after, scenario, roots):
    # The reproducible public Setup baselines are flat releases with stock root
    # launchers. A historical bridged launcher needs its own original evidence.
    base = before["base_build_id"]
    base_sha = get("before").get("base_manifest_sha256")
    need(is_sha(base_sha), ROOT_LAUNCH)
    if scenario == "fresh":
        need((base, base_sha) == (src["build_id"], src["manifest_sha256"]), ROOT_LAUNCH)
    elif scenario == "protected_local_024" or "protected_history" in refs:
        need((base, base_sha) == (W22_BUILD, W22_MANIFEST), ROOT_LAUNCH)
    elif src["version"] == "0.2.4" and scenario == "upgraded":
        need((base, base_sha) == (W23_BUILD, W23_MANIFEST), ROOT_LAUNCH)
    elif src["version"] == "0.2.5":
        archive = importlib.import_module("prepare-signed-update")
        expected = (W23_BUILD, W23_MANIFEST) if scenario == "full_slots" else (
            archive.PUBLIC_024_BUILD, archive.PUBLIC_024_MANIFEST)
        need((base, base_sha) == expected, ROOT_LAUNCH)
    root_manifest = _live_json(live, install / MANIFEST, MANIFEST_LIMIT, base_sha)
    need(_fields(root_manifest, build_id=base), ROOT_LAUNCH)
    verify_root_launch(get("notebook_write"), get("notebook_reopen"), installation=install,
                       desktop_image=_resource(_path(str(install)), after) / "yichen.exe",
                       roots=roots, root_pin=desktop_image(live, install, root_manifest), root_manifest_sha256=base_sha,
                       activation_sha256=refs["activation"]["sha256"], setup_exit=get("setup_exit"),
                       setup_exit_sha256=refs["setup_exit"]["sha256"], owner_digest=get("before")["owner"]["identity_digest"],
                       prior_pid=get("before")["desktop_pid"])


def _verify_live(root, install, get, refs, src, target, before, after, scenario, setup):
    try:
        live = ReadOnlySetup(root, install)
        session = install / ".yu" / f"u-{after['session_id']}"
        selected = install / ".r" / target["build_id"][:16]
        previous = install / ".r" / before["active_build_id"][:16] if before["active_build_id"] else install
        _live_owner(live, install, session, get("journal")["request"])
        live.file(install / "active-release.json", limit=65536, expected_sha=refs["activation"]["sha256"])
        live.absent(install / "active-release.next.json")
        live.absent(install / "data/system/maintenance-pending.json")
        live.absent(install / "data/system/maintenance-pending.next.json")
        expected_slots = {value[:16] for value in (after["active_build_id"], after["previous_build_id"]) if value}
        need(live.children(install / ".r") == expected_slots, "release.rolling_upgrade_live_member_changed")
        opened = get("setup_started")
        with live.pin_image(Path(setup["path"]), setup=True) as stamp:
            need(same_stamp(opened.get("image_stamp"), stamp), "release.rolling_upgrade_setup_process_unproved")
        roots = {"installation": directory_id(live.stamp(install)), "data": directory_id(live.stamp(install / "data"))}
        need(_fields(opened, roots=roots) and _fields(get("journal")["recovery_point"], **roots),
             "release.rolling_upgrade_bound_roots_changed")
        _verify_resource_sample(live, get)
        desktop_pin = desktop_image(live, selected, _live_json(live, selected / MANIFEST, MANIFEST_LIMIT, target["manifest_sha256"]))
        need(all(_fields(get(name), image_pin=desktop_pin) for name in ("notebook_write", "notebook_reopen")), NOTEBOOK)
        desktop_image(live, previous, _live_json(live, previous / MANIFEST, MANIFEST_LIMIT, src["manifest_sha256"]))
        live.file(session / JOURNAL, limit=2 << 20, expected_sha=refs["journal"]["sha256"])
        live.file(session / INVENTORY, limit=INVENTORY_LIMIT, expected_sha=refs["backup_inventory"]["sha256"])
        live.file(session / "installer-result.json", limit=1024**2, expected_sha=refs["retained_result"]["sha256"])
        for name, marker in get("cold")["pins"].items():
            _file_pin(live, install / "data" / name, marker, 1024**2)
            _file_pin(live, session / "old-data" / name, marker, 1024**2)
        if before["active_build_id"]:
            prior_session = install / ".yu" / f"u-{before['session_id']}"
            prior_digest = refs.get("prior_owner", {}).get("sha256")
            _live_owner(live, install, prior_session, get("prior_journal")["request"], digest=prior_digest)
            live.file(prior_session / JOURNAL, limit=2 << 20, expected_sha=refs["prior_journal"]["sha256"])
        if scenario in {"full_slots", "protected_local_024"}:
            if scenario == "full_slots":
                verify_retired(live, prior_session)
            for name in ("retention_intent", "retention_result"):
                live.file(session / (name.replace("_", "-") + ".json"), limit=65536, expected_sha=refs[name]["sha256"])
            state = get("before_refusal")["state"]
            active = before["active_build_id"][:16]
            need(_fields(state, installation=directory_id(live.stamp(install)), data=directory_id(live.stamp(install / "data")),
                         namespace=directory_id(live.stamp(install / ".yu")))
                 and state["sessions"][f"u-{before['session_id']}"] == directory_id(live.stamp(prior_session))
                 and state["slots"][active]["identity"] == directory_id(live.stamp(previous))
                 and state["owner"] == live.file(prior_session / "owner.json", limit=65536, pin=True)
                 and state["journal"] == live.file(prior_session / JOURNAL, limit=2 << 20, pin=True), REFUSAL)
        origin = None
        if scenario == "protected_local_024":
            live.absent(session / "retention-intent.next.json")
            live.absent(session / "retention-result.next.json")
            archive = _verify_protected_archive(live, _session(install, before["session_id"]))
            _verify_live_protected(live, install, get, refs, src, before, archive=archive)
            local_pins = _local_pins(live, install, before)
            need(_fields(state, local_protection=local_pins), REFUSAL)
            warning = _prior_cleanup_warning(live, install, get("prior_journal"), local_pins)
            need(canonical(warning) == canonical(state.get("prior_cleanup_warning")), PRIOR_WARNING)
            if target["version"] == "0.2.6":
                origin = _record_protected_origin(live, install, before, after, archive, warning=warning)
        elif _flat_local_024(src, target, scenario):
            live.absent(session / "retention-intent.json")
            live.absent(session / "retention-result.json")
            _verify_live_protected(live, install, get, refs, src, before, archive=None)
            # Keep this separate full-slot installation for future *online*
            # hops. The moved W23 case advances independently through Setup.
            origin = {"schema_version": 1, "installation": str(install), "session_id": after["session_id"],
                      "activation": live.file(install / "active-release.json", limit=65536, pin=True),
                      "local_protection": _local_pins(live, install, before)}
        elif scenario == "full_slots" and src["version"] == "0.2.5":
            selected = get("prior_journal")["activation"]["previous"]
            need(isinstance(state.get("local_protection"), dict)
                 and before["base_build_id"] == selected["base_build_id"] == W23_BUILD
                 and selected["session_id"] not in (before["session_id"], after["session_id"]), REFUSAL)
            verify_flat_protection(live, install, selected, expected=state["local_protection"])
        if "protected_history" in refs:
            try:
                _verify_carried_protection(root, live, install, get("protected_history"), get("journal"))
            except (OSError, KeyError, TypeError, AttributeError, ValueError) as error:
                raise ValueError(ANCESTRY) from error
        inventory = {row["path"]: row for row in get("backup_inventory")["inventory"]["data"]}
        _verify_notebook(live, install, session, get, refs, target, after, inventory)
        _verify_root_launch(live, install, get, refs, src, before, after, scenario, roots)
        return origin
    except OSError as error:
        raise ValueError("release.rolling_upgrade_live_installation_unproved") from error


def _case(root, evidence, case, source, target, setup, descriptor_sha, collector_sha, delivery=None):
    refs = case["artifacts"]
    scenario = case["scenario"]
    need(isinstance(refs, dict), "release.rolling_upgrade_raw_artifacts_required")
    names = BASE | ({"prior_journal"} if scenario != "fresh" else set())
    flat_local = _flat_local_024(source, target, scenario)
    if scenario in {"full_slots", "protected_local_024"}:
        names |= FULL
    if scenario == "protected_local_024" or flat_local:
        names |= PROTECTED
    if scenario == "full_slots" and "protected_history" in refs:
        names |= {"protected_history"}
    need(set(refs) == names, "release.rolling_upgrade_raw_artifacts_required")
    files, artifact_paths, diagnostics = {}, set(), {}
    for name, ref in refs.items():
        if name in {"setup_diagnostic", "refusal_diagnostic"}:
            need(set(ref) == {"path", "sha256"} and is_sha(ref["sha256"]), "release.rolling_upgrade_raw_artifacts_required")
            path = scoped_path(root, ref["path"], (".validation",))
            raw = _read_bound(path, DIAGNOSTIC_LIMIT)
            diagnostics[name] = path, raw
            need(hashlib.sha256(raw).hexdigest() == ref["sha256"],
                 "release.upgrade_evidence_digest_changed")
        else:
            limit = INVENTORY_LIMIT if name in {"backup_inventory", "preserved_inventory", "prior_data_certificate"} else (
                MANIFEST_LIMIT if name == "preserved_manifest" else 2 << 20 if name in {"journal", "prior_journal", "preserved_journal"}
                else 1024**2)
            path, files[name] = bound_json(root, ref, limit=limit)
        need(path.is_relative_to(evidence), "release.rolling_upgrade_evidence_must_share_reviewed_root")
        need(path not in artifact_paths, "release.rolling_upgrade_reused_artifact_path")
        artifact_paths.add(path)
    install_path = isolated_path(root, case["installation"])
    installation = _path(str(install_path))
    data = installation / "data"
    get = files.__getitem__
    if delivery is not None:
        delivery.require_continuation(get("protected_history"))
    preview, journal, before, after = get("preview"), get("journal"), get("before"), get("activation")
    original = journal["activation"]["previous"]
    base, active, inactive = _selection(original, installation, data)
    _selection(after, installation, data)
    has_slots = inactive is not None
    need((active or base) == source["build_id"] and has_slots == (scenario in {"full_slots", "protected_local_024"})
         and (scenario == "fresh") == (active is None)
         and _fields(preview, schema_version=1, ready=True, scope="whole_release_program_only",
                     current_version=source["version"], current_build_id=source["build_id"],
                     candidate_version=target["version"], candidate_build_id=target["build_id"],
                     backup_format="data_only_v2", backup_mode="installation_temporary",
                     installation_layout="managed_activation" if active else "flat_default_data",
                     activation=original if active else None)
         and _paths(preview, installation_root=installation, resource_root=_resource(installation, original),
                    data_root=data, backup_root=installation / ".yu"),
         "release.rolling_upgrade_source_state_unproved")
    if active:
        prior = get("prior_journal")
        need(_fields(prior, schema_version=3, phase=COMMITTED, error_code=None, candidate_version=source["version"])
             and _fields(prior["activation"], candidate=original)
             and _fields(prior["request"], expected_build_id=source["build_id"], session_id=original["session_id"])
             and _fields(prior["recovery_point"], candidate_manifest_sha256=source["manifest_sha256"])
             and _paths(prior["request"], installation_root=installation, data_root=data, backup_root=installation / ".yu"),
             "release.rolling_upgrade_prior_actual_commit_unproved")
        if source["version"] == "0.2.5":
            archive = importlib.import_module("prepare-signed-update")
            earlier = prior["activation"]["previous"]
            need(prior["previous_version"] == "0.2.4"
                 and (earlier["active_build_id"] or earlier["base_build_id"]) == archive.PUBLIC_024_BUILD
                 and original["previous_build_id"] == earlier["active_build_id"]
                 and earlier["previous_build_id"] is None
                 and prior["recovery_point"]["previous_manifest_sha256"] == archive.PUBLIC_024_MANIFEST,
                 "release.rolling_upgrade_q1_to_a25_commit_required")
    session_path = _committed(journal, source, target, installation, data, refs["backup_inventory"]["sha256"], original, after)
    session = after["session_id"]
    archive = preview["archive_source"]
    exe = _path(str(setup["path"]))
    need(_fields(archive, descriptor_sha256=descriptor_sha) and _paths(archive, asset_root=exe.parent)
         and _fields(journal, setup_archive_descriptor_sha256=descriptor_sha)
         and _paths(journal["request"], candidate_root=_path(preview["candidate_root"]))
         and _path(preview["candidate_root"]) == _path(archive["staging_root"]) / "payload",
         "release.rolling_upgrade_wrong_setup_archive")
    offer = preview.get("retention_offer")
    retirement = "not_requested"
    if has_slots:
        warning = get("before_refusal")["state"].get("prior_cleanup_warning") if scenario == "protected_local_024" else None
        retirement = _verify_retention(get, offer, scenario, prior, original, journal["recovery_point"],
                                        source, target, installation, session, warning=warning)
    else:
        need(offer is None and journal["recovery_point"].get("retirement_approval_sha256") is None,
             "release.rolling_upgrade_unexpected_retention")
        if flat_local:
            _flat_prior(prior, original, installation)
            _verify_local_024(get, prior, installation, installation)
    if scenario == "protected_local_024" or flat_local:
        need(refs["preserved_manifest"]["sha256"] == W23_MANIFEST
             and refs["preserved_journal"]["sha256"] == refs["prior_journal"]["sha256"]
             and refs["preserved_inventory"]["sha256"] == prior["inventory_sha256"],
             "release.rolling_upgrade_preserved_original_bytes_changed")
    result, started = get("result"), get("started")
    common = dict(schema_version=1, session_id=session, current_build_id=source["build_id"], candidate_build_id=target["build_id"])
    journal_path = session_path / "maintenance-journal.json"
    need(_fields(started, **common, outcome="uncertain") and _paths(started, journal_path=journal_path)
         and _fields(result, **common, outcome="committed", phase=COMMITTED, active_build_id=target["build_id"],
                     recovery_status="committed", backup_cleanup="retained", error_code=None, prior_backup_retirement=retirement)
         and result.get("prior_backup_retirement_error_code") is None and result.get("prior_backup_retirement_diagnostic") is None
         and _paths(result, journal_path=journal_path, retained_result_path=session_path / "installer-result.json")
         and refs["result"]["sha256"] == refs["retained_result"]["sha256"], "release.rolling_upgrade_setup_result_unproved")
    opened, exited = get("setup_started"), get("setup_exit")
    pid = opened.get("pid")
    need(set(opened) == {"schema_version", "pid", "image", "sha256", "installation", "started_ns",
                         "mode", "roots", "image_stamp", "source_manifest_sha256", "before_sha256",
                         "resource_sample", "collector_sha256"}
         and _pid(pid) and _fields(opened, schema_version=3, sha256=setup["sha256"], collector_sha256=collector_sha,
                                   mode="bound_update", source_manifest_sha256=source["manifest_sha256"],
                                   before_sha256=refs["before"]["sha256"])
         and _fields(exited, **opened, exit_code=0) and _paths(opened, image=exe, installation=installation)
         and type(opened.get("started_ns")) is int and type(exited.get("exited_ns")) is int
         and type(journal.get("updated_at_ms")) is int
         and 0 < opened["started_ns"] // 10**6 <= journal["updated_at_ms"] <= exited["exited_ns"] // 10**6,
         "release.rolling_upgrade_setup_process_unproved")
    diagnostic_path, diagnostic_raw = diagnostics["setup_diagnostic"]
    events = read_installer_diagnostic(diagnostic_path, expected_pid=pid, expected_exit=0, expected_mode="update",
                                       pinned_raw=diagnostic_raw)["events"]
    refusal_count = _verify_refusal(get, original, source, installation, refs, opened, journal, diagnostic_raw,
                                    diagnostics["refusal_diagnostic"][1], diagnostic_path) if has_slots else None
    _wrapper_sequence(events, has_slots, refusal_count)
    cold = get("cold")
    _owner_readback(before, source, installation, data, _resource(installation, original))
    _owner_readback(cold, target, installation, data, _resource(installation, after))
    inventory = get("backup_inventory")
    need(_fields(inventory, schema_version=2, data_scope=BACKUP_SCOPE), "release.rolling_upgrade_inventory_unproved")
    members = inventory["inventory"]
    data_rows = {row["path"]: row for row in members["data"]}
    pins = _data_pins(before)
    need(all(data_rows.get(key) == {"path": key, **mark} for key, mark in pins.items())
         and _fields(members, program=[], program_directories=[])
         and _fields(cold, pins=pins, setup_session_id=session,
                     journal_sha256=refs["journal"]["sha256"], inventory_sha256=refs["backup_inventory"]["sha256"])
         and cold["owner"]["identity_digest"] == before["owner"]["identity_digest"]
         and len({before["desktop_pid"], cold["desktop_pid"], pid}) == 3,
         "release.rolling_upgrade_same_owner_or_data_unproved")
    origin = _verify_live(root, install_path, get, refs, source, target, original, after, scenario, setup)
    return install_path, session, origin


def verify(root, ref, sources, target, setup, descriptor_sha, *, delivery=None):
    path, plan = bound_json(root, ref)
    need(path.parent != root / ".validation" and _fields(plan, schema_version=2, kind=KIND, target=target,
                                                        setup_sha256=setup["sha256"], setup_descriptor_sha256=descriptor_sha)
         and set(plan) == {"schema_version", "kind", "target", "setup_sha256", "setup_descriptor_sha256", "cases"},
         "release.rolling_upgrade_candidate_evidence_required")
    builds = {source["build_id"]: source for _, source in sources}
    local = target["version"] == "0.2.6"
    if local:
        q1, _ = local_026_sources()
        need(builds.get(q1["build_id"]) == q1, LOCAL_026_COVERAGE)
        _local_026_q1_cases(plan["cases"])
    else:
        need(isinstance(plan["cases"], list) and len(builds) <= len(plan["cases"]) <= len(builds) + 3,
             "release.rolling_upgrade_setup_coverage_incomplete")
    coverage, sessions, installs = set(), set(), set()
    protected_carried, protected_origin, online_origin = False, None, None
    collector_sha = digest_file(Path(__file__).with_name("collect-setup-rehearsal.py"))
    for case in plan["cases"]:
        need(isinstance(case, dict) and set(case) == CASE_FIELDS,
             "release.rolling_upgrade_setup_case_invalid")
        build, scenario = case["source_build_id"], case["scenario"]
        need(build in builds and scenario in {"fresh", "upgraded", "full_slots", "protected_local_024"}
             and (build, scenario) not in coverage, "release.rolling_upgrade_setup_case_invalid")
        carries = (scenario == "full_slots" and "protected_history" in case["artifacts"]
                   and delivery is not None and builds[build] == delivery.identity)
        install, session, origin = _case(root, path.parent, case, builds[build], target, setup, descriptor_sha,
                                         collector_sha, delivery if carries else None)
        need(install not in installs and session not in sessions, "release.rolling_upgrade_reused_setup_transaction")
        coverage.add((build, scenario))
        installs.add(install)
        sessions.add(session)
        protected_carried |= carries
        if origin is not None and scenario == "upgraded":
            need(online_origin is None and _flat_local_024(builds[build], target, scenario), ANCESTRY)
            online_origin = origin
        elif origin is not None:
            need(protected_origin is None, ANCESTRY)
            protected_origin = origin
    if local:
        need(protected_origin is not None and online_origin is not None, ANCESTRY)
    else:
        need({build for build, _ in coverage} == set(builds)
             and any(scenario in {"full_slots", "protected_local_024"} for _, scenario in coverage),
             "release.rolling_upgrade_setup_coverage_incomplete")
    version = re.fullmatch(r"(\d+)\.(\d+)\.(\d+)", target["version"], flags=re.ASCII)
    need(version is not None, "release.rolling_upgrade_public_version_unproved")
    if tuple(map(int, version.groups())) > (0, 2, 6):
        need(protected_carried, ANCESTRY)
        need(all((build, "fresh") in coverage for build in builds), "release.rolling_upgrade_fresh_source_required")
    result = {"setup_rehearsal_sha256": ref["sha256"], "setup_cases": _setup_case_summary(coverage)}
    if protected_origin is not None:
        result["protected_origin"] = protected_origin
        result["online_origin"] = online_origin
    return result
