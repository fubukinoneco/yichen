"""Observe an explicitly approved, post-publication desktop update on the online proof installation."""
from __future__ import annotations

import argparse
from importlib import import_module
import os
from pathlib import Path
import re
import sys

import release_online_upgrade as online
import release_rolling_upgrade as gate
from release_notebook_probe import NotebookReader
from release_online_handoff import observe_handoff
from release_provenance import digest, need
from release_setup_live import isolated_path
from release_source_inputs import ROOT, write_new_json

setup = import_module("collect-setup-rehearsal")


def _original_title(live, added):
    spec = live.lane.probe
    relative, _ = gate.notebook_probe(spec)
    with live.cold_sqlite(live.installation / "data" / relative, limit=gate.NOTEBOOK_LIMIT) as (db, _):
        reader = NotebookReader(db, spec)
        result = db.execute(f"SELECT title FROM {reader.documents} WHERE id=?", (spec["original"]["document_id"],)).fetchone()
        need(result is not None and re.fullmatch(r"QA Setup [a-zA-Z0-9 ._-]{1,96}", result[0])
             and db.execute(f"SELECT 1 FROM {reader.documents} WHERE title=? LIMIT 1", (added,)).fetchone() is None, gate.NOTEBOOK)
        return result[0]


def _cold(live, temporary, committed, pin, handoff, original, added, *, first):
    lane, install = live.lane, live.installation
    previous = lane.reopened["root_launch"]
    owner, person = gate.notebook_probe(lane.probe)[1], lane.probe["person"]
    if first:
        print(f"First cold launch: inspect the existing QA notes. Create a new paged note '{added}' and save this exact body:\n"
              f"After upgrading YiChen, I wrote and reopened this note. {added.removeprefix('QA Setup ')}", flush=True)
    else:
        print("Second cold launch: reopen and check the old and new QA notes without editing.", flush=True)
    image = lane.selected / "yichen.exe"
    with live.pin_image(image) as stamp:
        need(stamp == pin["stamp"], online.COMMIT)
        row, proof = setup._observe_root_desktop(live, install, image, temporary, handoff["helper"], person, owner)
        with live.cold_writer():
            setup._desktop_pending_absent(live, install)
            activation = committed["records"]["activation"]
            need(live.file(install / "active-release.json", limit=65536, pin=True) == activation
                 and gate.read_resource_sample(live) == lane.reopened["resource_sample"], online.COMMIT)
            spec = gate.discover_notebook_probe(live, install / "data", person, lane.probe["workspace"], original, added)
            need(spec["original"] == lane.probe["original"], gate.NOTEBOOK)
            sample = gate.read_notebook_probe(live, install / "data", spec)
    return spec, {**row, "schema_version": 2, "installation": str(install), "image_pin": pin,
                  "collector_sha256": committed["collector_sha256"], "build_id": lane.target["build_id"],
                  "manifest_sha256": lane.target["manifest_sha256"], "probe_sha256": digest(spec), "sample": sample,
                  "resource_sample": lane.reopened["resource_sample"],
                  "root_launch": {**proof, "roots": previous["roots"], "root_image_pin": previous["root_image_pin"],
                                  "handoff_sha256": digest(handoff), "activation_sha256": activation["sha256"],
                                  "root_manifest_sha256": gate.W23_MANIFEST}}


def collect(args):
    need(os.name == "nt" and args.confirm_isolated_online and sys.stdin.isatty()
         and re.fullmatch(r"QA Setup [a-zA-Z0-9][a-zA-Z0-9 ._-]{0,95}", args.added_title)
         and args.added_title == args.added_title.rstrip(), online.ERROR)
    output = setup._evidence_path(args.output)
    need(output.name == online.REPORT_NAME, online.ERROR)
    setup._require_new(output)
    approval = {name: {"path": str(getattr(args, name)), "sha256": getattr(args, name + "_sha256")}
                for name in ("approved_plan", "published_receipt")}
    delivery, plan, published, origin = gate.public_approval(ROOT, approval)
    lane = online.bind_lane(ROOT, approval, delivery, plan, published, origin)
    install = isolated_path(ROOT, args.installation)
    need(install == lane.installation, online.ERROR)
    collector_sha = online.preflight_collector(ROOT, plan, args.target_inputs)
    live = online.ReadOnlyOnline(ROOT, lane)
    previous = lane.reopened["root_launch"]
    source = lane.resource / "yichen.exe"
    with live.pin_update_roots() as roots, live.pin_temporary(args.temporary), live.pin_image(install / "yichen.exe") as root:
        need(roots == previous["roots"] and root == previous["root_image_pin"]["stamp"], online.ERROR)
        with live.pin_image(source) as source_stamp:
            need(source_stamp == lane.reopened["image_pin"]["stamp"], online.ERROR)
            with live.cold_writer():
                before, tasks = live.prior(), live.task_names()
                original = _original_title(live, args.added_title)
            print(f"Isolated online rehearsal: {install}\n{lane.source['version']} -> {lane.target['version']}. "
                  "Use only the approved QA account. Do not edit notes on the old build.", flush=True)
            handoff = observe_handoff(live, install, source, live.helper, temporary=args.temporary,
                                      person=lane.probe["person"], owner=gate.notebook_probe(lane.probe)[1],
                                      expected_args=lane.expected_args, checkpoint=lambda: live.checkpoint(before, tasks))
        with live.cold_writer():
            committed, _, pin = online.verify_commit(live, handoff, executing=True)
            need(committed["collector_sha256"] == collector_sha, online.COMMIT)
        cold = (live, args.temporary, committed, pin, handoff, original, args.added_title)
        spec, write = _cold(*cold, first=True)
        spec_again, reopen = _cold(*cold, first=False)
        need(spec_again == spec, gate.NOTEBOOK)
        with live.cold_writer():
            proof = online.prove(live, handoff, spec, write, reopen)
            need(all(committed[key] == proof[key] for key in committed), online.COMMIT)
    write_new_json(output, proof)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("approved-plan", "published-receipt", "target-inputs", "installation", "temporary", "output"):
        parser.add_argument("--" + key, type=Path, required=True)
    for key in ("approved-plan-sha256", "published-receipt-sha256", "added-title"):
        parser.add_argument("--" + key, required=True)
    parser.add_argument("--confirm-isolated-online", action="store_true", required=True)
    args = parser.parse_args()
    try:
        collect(args)
    except (OSError, KeyError, ValueError, TypeError, AttributeError, EOFError, KeyboardInterrupt):
        parser.exit(2, "Online proof not established. Preserve the installation and all evidence. Do not replay the update.\n")


if __name__ == "__main__":
    main()
