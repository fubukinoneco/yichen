"""All files here are inert protocol fixtures, not installed acceptance."""
from __future__ import annotations

import hashlib
import importlib
import json
import os
from pathlib import Path
import sqlite3
import ctypes
from ctypes import wintypes
from types import SimpleNamespace

import pytest

from tests.release.fixtures.local_setup_026 import q1_cases, q1_summary
from tests.release.test_private_github_release import asset, record

pytestmark = pytest.mark.skipif(os.name != "nt", reason="setup live evidence uses original NTFS object identities")
SAMPLE, DESKTOP, UPDATER = b"inert sample", b"inert desktop", b"inert updater"


def _stamp(raw):
    return {"sha256": hashlib.sha256(raw).hexdigest(), "size_bytes": len(raw)}


def _program(version, build):
    return {"version": version, "build_id": build, "program_files": [
        {"path": "yichen.exe", **_stamp(DESKTOP)}, {"path": "runtime/maintenance/yichen-updater.exe", **_stamp(UPDATER)}]}


def _identity(version, build):
    return {"version": version, "build_id": build,
            "manifest_sha256": _stamp(json.dumps(_program(version, build)).encode())["sha256"]}


def _pin(ref):
    return {name: ref[name] for name in ("path", "sha256")}


def _put_document(db, document, op_id, *, version=2):
    doc_id, revision, timestamp = (document[key] for key in ("id", "revision", "updatedAt"))
    receipt = {"document_id": doc_id, "operation_id": op_id, "revision": revision, "updated_at": timestamp}
    suffix = "_v3" if version == 3 else ""
    db.execute(f"INSERT INTO documents{suffix} VALUES(?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET title=excluded.title,"
                "kind=excluded.kind,revision=excluded.revision,updated_at=excluded.updated_at,payload=excluded.payload",
                (doc_id, document["title"], document["kind"], revision, timestamp, json.dumps(document)))
    db.execute(f"INSERT INTO operations{suffix} VALUES(?,?,?)",
               (op_id, "3" * 64, json.dumps({"document": document, "receipt": receipt})))


def _put_note(db, request, timestamp, *, revision=1, body="", version=2):
    doc_id = request["document_id"]
    document = {"id": doc_id, "revision": revision, "updatedAt": timestamp, "title": f"QA Setup {doc_id}",
                "kind": "paged", "page": {}, "leaves": [],
                "content": {"header": [], "main": [{"value": body}] if body else [], "footer": []}}
    _put_document(db, document, request["operation_id"], version=version)


def _create_nb(path, spec, *, original_body="Old synthetic sample.", version=2):
    path.parent.mkdir(parents=True)
    db = sqlite3.connect(path)
    try:
        # Same table shape as the sealed Notebook owner and Rust migration fixtures.
        db.executescript("""
            PRAGMA user_version=17;
            PRAGMA application_id=23117;
            CREATE TABLE owner(singleton INTEGER PRIMARY KEY CHECK(singleton=1),person TEXT NOT NULL,workspace TEXT NOT NULL,version INTEGER NOT NULL);
            CREATE TABLE documents(id TEXT PRIMARY KEY,title TEXT NOT NULL,kind TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),updated_at TEXT NOT NULL,payload TEXT NOT NULL);
            CREATE TABLE operations(id TEXT PRIMARY KEY,fingerprint TEXT NOT NULL,result TEXT NOT NULL);
            CREATE TABLE templates(id TEXT PRIMARY KEY,revision INTEGER NOT NULL CHECK(revision>0),payload TEXT NOT NULL);
            CREATE TABLE checkpoints(draft_id TEXT PRIMARY KEY,instance_id TEXT NOT NULL,document_id TEXT NOT NULL,revision INTEGER NOT NULL CHECK(revision>0),base_revision INTEGER,generation INTEGER NOT NULL,payload TEXT NOT NULL);
            CREATE INDEX checkpoints_instance ON checkpoints(instance_id);
        """)
        db.execute("INSERT INTO owner VALUES(1,?,?,?)", (spec["person"], spec["workspace"], version))
        _put_note(db, spec["original"], "1970-01-01T00:00:11.000Z", body=original_body)
        old = {"recordVersion": 1, "id": "second-note", "kind": "workbook", "title": "Old workbook",
               "revision": 1, "updatedAt": "1970-01-01T00:00:11.000Z"}
        old["nativeDocument"] = {"format": "yichen.office", "formatVersion": 1, "kind": old["kind"], "id": old["id"],
            "title": old["title"], "assets": [], "engine": {"id": "univer.sheets", "version": "1.2.0", "snapshotVersion": 1},
            "model": {"id": old["id"], "name": old["title"], "sheetOrder": ["sheet-a"], "sheets": {
                "sheet-a": {"id": "sheet-a", "name": "Data", "rowCount": 100, "columnCount": 12,
                            "cellData": {"0": {"0": {"v": "Retain this spreadsheet cell.", "t": 1}}}}}}}
        _put_document(db, old, "second-op")
        old["nativeDocument"]["model"]["sheets"]["sheet-a"]["cellData"]["0"]["0"]["v"] = "Recoverable spreadsheet edit."
        db.execute("INSERT INTO checkpoints VALUES(?,?,?,?,?,?,?)",
                   ("existing-draft", "old-instance", old["id"], 4, 1, 8, json.dumps(old)))
        if version == 2:
            db.execute("ALTER TABLE checkpoints ADD COLUMN recovery_intent TEXT")
            intent = {"version": 1, "operation_id": "unconfirmed-office-op", "document_id": old["id"],
                      "expected_revision": 1, "document": old, "draft_id": "existing-draft", "generation": 8}
            db.execute("UPDATE checkpoints SET recovery_intent=?", (json.dumps(intent),))
        template = {"id": "existing-template", "name": "Old template", "page": {}, "createdAt": old["updatedAt"],
                    "content": {"header": [], "main": [{"value": "Retain this template."}], "footer": []}}
        db.execute("INSERT INTO templates VALUES(?,?,?)", (template["id"], 1, json.dumps(template)))
        db.execute("INSERT INTO operations VALUES(?,?,?)", ("existing-template-save", "5" * 64,
                   json.dumps({"id": template["id"], "revision": 1, "template": template})))
        db.commit()
    finally:
        db.close()


def _convert_nb(db, version):
    db.execute("PRAGMA journal_mode=WAL")
    if version == 1:
        db.execute("ALTER TABLE checkpoints ADD COLUMN recovery_intent TEXT")
    db.executescript("""
        ALTER TABLE documents RENAME TO documents_v3;
        ALTER TABLE operations RENAME TO operations_v3;
        ALTER TABLE templates RENAME TO templates_v3;
        ALTER TABLE checkpoints RENAME TO checkpoints_v3;
        CREATE TABLE receipt_chunks(
            digest BLOB PRIMARY KEY CHECK(typeof(digest)='blob' AND length(digest)=32),
            bytes BLOB NOT NULL CHECK(typeof(bytes)='blob' AND length(bytes) BETWEEN 1 AND 32768)
        ) WITHOUT ROWID;
        UPDATE owner SET version=3;
    """)
    old = db.execute("SELECT result FROM operations_v3 WHERE id='old-op'").fetchone()[0].encode()
    chunks = [old[i:i + 32768] for i in range(0, len(old), 32768)]
    keys = [hashlib.sha256(part).digest() for part in chunks]
    db.executemany("INSERT OR IGNORE INTO receipt_chunks VALUES(?,?)", zip(keys, chunks))
    packed = b"YNBR\x01" + len(old).to_bytes(4, "little") + hashlib.sha256(old).digest() + b"".join(keys)
    db.execute("UPDATE operations_v3 SET result=? WHERE id='old-op'", (packed,))


@pytest.fixture
def rehearsal(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    gate = importlib.import_module("release_rolling_upgrade")
    monkeypatch.setattr(gate, "W22_MANIFEST", _identity("0.2.2", gate.W22_BUILD)["manifest_sha256"])
    stamp = _stamp(SAMPLE)
    source = _identity("0.2.2", "1" * 64)
    target = _identity("0.2.5", "3" * 64)
    setup = asset(tmp_path, "build/setup/YiChen-Setup.exe", b"inert Setup")
    setup["path"] = tmp_path / setup["path"]
    descriptor = "c" * 64
    return gate, tmp_path, source, target, setup, descriptor, stamp


def _store_old_cleanup_warning(gate, live, install, prior, write, put_bytes, *, torn):
    previous = prior["activation"]["previous"]
    retired = previous["previous_build_id"]
    point = prior["recovery_point"]
    old_session = gate._session(install, previous["session_id"])
    local = gate._session(install, prior["request"]["session_id"])
    trace = local / "retiring-slot"
    old_manifest = write(trace / gate.MANIFEST, _program("0.2.2", retired))
    inactive = install / ".r" / retired[:16]
    old_request = {**prior["request"], "session_id": previous["session_id"], "expected_build_id": gate.W23_BUILD,
                   "program_root": str(inactive)}
    put_bytes(old_session / "old-data" / "inert-old-marker", b"older backup, potentially partially cleaned")
    write(old_session / "owner.json", {"schema_version": 1, "directory": live.stamp(old_session), "request": old_request})
    offer = {"backup_session": str(old_session), "backup_version": "0.2.2", "backup_build_id": retired,
             "inactive_slot": str(inactive), "removes_p17_recovery": False,
             "confirmation_sha256": point["retirement_approval_sha256"]}
    write(local / "retention-intent.json", {"schema_version": 2, "new_session_id": prior["request"]["session_id"],
        "human_explicit_waiver": False, "plan": {"offer": offer, "prior_request": old_request,
        "raw_active": point["original_activation_json"], "prior_evidence_sha256": "7" * 64,
        "installation": point["installation"], "data": point["data"],
        "current_manifest_sha256": point["previous_manifest_sha256"], "candidate_build_id": prior["request"]["expected_build_id"],
        "candidate_manifest_sha256": point["candidate_manifest_sha256"],
        "inactive": {"path": str(inactive), "identity": gate.directory_id(live.stamp(trace)),
                     "manifest_sha256": old_manifest["sha256"]}}})
    result = {"schema_version": 1, "new_session_id": prior["request"]["session_id"],
        "confirmation_sha256": point["retirement_approval_sha256"], "outcome": "retained_warning",
        "error_code": "maintenance.retention_prior_cleanup_incomplete"}
    if torn:
        result["diagnostic"] = {"phase": "verify_committed_selection", "error_code": "maintenance.retention_cleanup_unconfirmed"}
        put_bytes(local / "retention-result.next.json", b"")
    write(local / "retention-result.json", result)


def _old_cleanup_binding(live, local):
    # Independent fixture-side encoding of the four retained_source stamps.
    raw = lambda name: hashlib.sha256((local / name).read_bytes()).digest()
    stamps = [(name, live.file(local / name, limit=2 << 20)) for name in ("backup-inventory.json",
              "owned-old-data.json", "candidate-manifest.json", "owned-previous-program.json")]
    metadata = hashlib.sha256(b"yichen.backup-retention-prior-metadata.v2\0" + raw("maintenance-journal.json")
        + raw("owner.json") + json.dumps(stamps, separators=(",", ":")).encode()).hexdigest()
    next_name = "retention-result.next.json"
    refinements = raw(next_name) if (local / next_name).exists() else b""
    warning = hashlib.sha256(b"yichen.backup-retention-warning-evidence.v1\0" + raw("retention-intent.json")
        + raw("retention-result.json") + refinements).hexdigest()
    return hashlib.sha256(f"yichen.backup-retention-prior-warning.v1\0{metadata}{warning}".encode()).hexdigest()


def make_case(fixture, label, *, scenario="full_slots", prior_id=None, prior_manifest=None,
              consent=("cancelled", "passed"), refusal_effect=False, notebook_version=2, notebook_seed=None,
              prior_warning=None):
    gate, root, source, target, setup, descriptor, stamp = fixture
    install = root / ".work" / f"ugproof-{hashlib.sha256(label.encode()).hexdigest()[:12]}" / "i"
    evidence = root / ".validation/rehearsal" / label
    data, backups = install / "data", install / ".yu"
    identifier, old_session = (hashlib.sha256(f"{label}:{kind}".encode()).hexdigest() for kind in ("after", "before"))
    base = "2" * 64 if scenario != "fresh" else source["build_id"]
    full = scenario in {"full_slots", "protected_local_024"}
    protected = scenario == "protected_local_024"
    flat_local = scenario == "upgraded" and source["version"] == "0.2.4" and target["version"] == "0.2.6"
    prior_id = prior_id or "6" * 64
    base_version = source["version"] if scenario == "fresh" else "0.2.1"
    if protected:
        base, base_version = gate.W22_BUILD, "0.2.2"
    elif flat_local:
        base, base_version = gate.W23_BUILD, "0.2.3"
    elif source["version"] == "0.2.5" and scenario != "fresh":
        base, base_version = (gate.W23_BUILD, "0.2.3") if full else (prior_id, "0.2.4")
    before = {"schema_version": 2, "installation_root": str(install), "data_root": str(data),
              "base_build_id": base, "active_build_id": source["build_id"] if scenario != "fresh" else None,
              "previous_build_id": prior_id if full else None, "session_id": old_session}
    after = {**before, "active_build_id": target["build_id"], "previous_build_id": before["active_build_id"],
             "session_id": identifier}
    resource = install / ".r" / source["build_id"][:16] if before["active_build_id"] else install
    new_resource = install / ".r" / target["build_id"][:16]
    stage = install.parent / "t-abcdef01" / "ns-stage"
    session = backups / f"u-{identifier}"
    journal_file = session / "maintenance-journal.json"
    live = gate.ReadOnlySetup(root, install)

    def write(path, value):
        return record(root, path.relative_to(root).as_posix(), value)

    def put_bytes(path, raw):
        return asset(root, path.relative_to(root).as_posix(), raw)

    write(resource / gate.MANIFEST, _program(source["version"], source["build_id"]))
    put_bytes(resource / "yichen.exe", DESKTOP)
    if resource != install:
        write(install / gate.MANIFEST, _program(base_version, base))
        put_bytes(install / "yichen.exe", DESKTOP)
    base_sha = _stamp((install / gate.MANIFEST).read_bytes())["sha256"]
    (data / "system").mkdir(parents=True)
    backups.mkdir()
    req = {"program_root": str(resource), "data_root": str(data), "installation_root": str(install),
           "candidate_root": str(stage / "payload"), "backup_root": str(backups), "session_id": identifier,
           "expected_build_id": target["build_id"]}
    samples = {"qa-setup-rehearsal/revision.json": stamp, "qa-setup-rehearsal/sample.bin": stamp}
    for name in samples:
        put_bytes(data / name, SAMPLE)
    resource_probe = importlib.import_module("release_setup_live")
    resource_marker = put_bytes(install / resource_probe.RESOURCE_SAMPLE, resource_probe.RESOURCE_SAMPLE_BYTES)
    resource_sample = gate.read_resource_sample(live)
    new_id = "new-note" if notebook_seed is None else "new-note-" + target["version"]
    op_prefix = "new" if notebook_seed is None else new_id
    spec = {"schema_version": 2, "person": "d" * 64, "workspace": "f" * 32,
            "original": {"document_id": "old-note", "operation_id": "old-op"},
             "added": {"document_id": new_id, "creation_operation_id": f"{op_prefix}-create", "operation_id": f"{op_prefix}-op"}}
    relative, owner_digest = gate.notebook_probe(spec)
    convert = notebook_version < 3 and tuple(map(int, target["version"].split("."))) >= (0, 2, 6)
    if notebook_seed is None:
        _create_nb(data / relative, spec, version=notebook_version, original_body="Old synthetic sample." * (4000 if convert else 1))
    else:
        put_bytes(data / relative, notebook_seed)
    if target["version"] == "0.2.6":
        with sqlite3.connect(data / relative) as db:
            db.execute("INSERT INTO operations VALUES(?,?,?)",
                       ("other-old-key", "5" * 64, json.dumps({"deleted": True, "id": "template-old"})))
        db.close()
    original_db = (data / relative).read_bytes()
    inventory = {"schema_version": 2, "data_scope": gate.BACKUP_SCOPE, "inventory": {
        "program": [], "program_directories": [], "data_directories": ["qa-setup-rehearsal"],
        "data": [{"path": name, **pin} for name, pin in samples.items()] + [{"path": relative, **_stamp(original_db)}]}}
    refs = {}

    def put(name, value):
        refs[name] = _pin(record(root, (evidence / (name + ".json")).relative_to(root).as_posix(), value))
        return refs[name]["sha256"]

    old_witness = {"schema_version": 1, "installation": str(install), "desktop_pid": 23456,
                   "base_manifest_sha256": base_sha,
                   "build_id": source["build_id"], "manifest_sha256": source["manifest_sha256"],
                   "normal_close_observed": True, "pending_present": False,
                   "selected": {"pid": 23456, "image": str(resource / "yichen.exe"), "native_data_root": str(data)},
                   "owner": {"identity_digest": owner_digest, "normal_native_owner_ready": True, "notes_visible_manually_witnessed": True},
                   "pins": samples, "resource": {key: resource_marker[key] for key in ("size_bytes", "sha256")}}
    approval = "b" * 64
    roots = {"installation": gate.directory_id(live.stamp(install)), "data": gate.directory_id(live.stamp(data))}
    point = {"schema_version": 2, **roots, "previous_manifest_sha256": source["manifest_sha256"],
             "candidate_manifest_sha256": target["manifest_sha256"]}
    if full:
        point["retirement_approval_sha256"] = approval
    validation = {"scope": gate.SAME_CONTRACT, "data_snapshot_unchanged": True,
                  "owner_contracts_unchanged": True, "authenticated_owner_readback_performed": False}
    if target["version"] == "0.2.6":
        validation = {**validation, "scope": gate.LOCAL_026, "owner_contracts_unchanged": False}
    preview = {"schema_version": 1, "ready": True, "scope": "whole_release_program_only",
               "backup_format": "data_only_v2", "backup_mode": "installation_temporary",
               "installation_layout": "flat_default_data" if scenario == "fresh" else "managed_activation",
               "current_version": source["version"], "current_build_id": source["build_id"], "candidate_version": target["version"],
               "candidate_build_id": target["build_id"], "activation": before if before["active_build_id"] else None,
               "installation_root": str(install), "resource_root": str(resource), "data_root": str(data),
               "backup_root": str(backups), "candidate_root": str(stage / "payload"),
               "archive_source": {"staging_root": str(stage), "asset_root": str(setup["path"].parent), "descriptor_sha256": descriptor}}
    inv_sha = put("backup_inventory", inventory)
    journal = {"schema_version": 3, "phase": gate.COMMITTED, "error_code": None, "inventory_sha256": inv_sha, "updated_at_ms": 12_002,
               "setup_archive_descriptor_sha256": descriptor,
               "previous_version": source["version"], "candidate_version": target["version"],
               "activation": {"previous": before, "candidate": after}, "program_only_validation": validation,
               "request": req, "recovery_point": point}
    old_dir = backups / f"u-{old_session}"
    write(backups / "owner.json", {"schema_version": 1, "kind": "installer_temporary_backups", "installation_root": str(install),
                                  "installation": live.stamp(install), "directory": live.stamp(backups)})

    def store_local(prior, candidate, previous_build, *, collect):
        old_session = prior["request"]["session_id"]
        old_dir = backups / f"u-{old_session}"
        old_point = prior["recovery_point"]
        old_data = old_dir / "old-data"
        parked = install / ".r" / previous_build[:16] if protected else install
        recovery = old_dir / "local-023-to-024-recovery"
        old_program = _program("0.2.3", previous_build)
        old_candidate = _program(candidate["version"], candidate["build_id"])
        pg = "postgres/cluster/PG_VERSION"
        pg_contents = b"17\n"
        put_bytes(old_data / pg, pg_contents)
        put_bytes(recovery / "yichen-updater.exe", UPDATER)
        put_bytes(parked / "yichen.exe", DESKTOP)
        put_bytes(parked / gate.HELPER, UPDATER)
        write(parked / gate.MANIFEST, old_program)
        write(old_dir / "candidate-manifest.json", old_candidate)
        old_inventory = {**inventory, "inventory": {"program": [], "program_directories": [],
            "data": [{"path": pg, **_stamp(pg_contents)}], "data_directories": ["postgres", "postgres/cluster"]}}

        def certificate(path, label, files):
            nodes = {"": live.stamp(path)}
            for relative in files:
                member = path / relative
                nodes[relative] = live.file(member, limit=1024**2)
                for parent in member.parents:
                    if parent == path:
                        break
                    nodes[parent.relative_to(path).as_posix()] = live.stamp(parent)
            return {"schema_version": 1, "session_id": old_session, "label": label, "nodes": nodes}

        program_sha = None
        if protected:
            program_sha = write(old_dir / "owned-previous-program.json", certificate(parked,
                "previous-program-reference", ["yichen.exe", gate.HELPER, gate.MANIFEST]))["sha256"]
        else:
            old_point["original_activation_json"] = None
        data_cert = certificate(old_data, "old-data", [pg])
        write(old_dir / "owned-old-data.json", data_cert)
        if collect:
            put("prior_data_certificate", data_cert)
        prior["request"]["program_root"] = str(parked)
        owner = {"schema_version": 1, "request": prior["request"], "directory": live.stamp(old_dir)}
        write(old_dir / "owner.json", owner)
        if collect:
            put("prior_owner", owner)
        old_point.update(installation=gate.directory_id(live.stamp(install)), data=gate.directory_id(live.stamp(data)),
            local_023_to_024={"schema_version": 1, "recovery_owner": gate.directory_id(live.stamp(recovery)),
                "helper_sha256": _stamp(UPDATER)["sha256"]},
            session=gate.directory_id(live.stamp(old_dir)), data_snapshot=gate.directory_id(live.stamp(old_data)),
            previous_program=gate.directory_id(live.stamp(parked)), previous_program_certificate_sha256=program_sha)
        prior["program_only_validation"] = {**validation, "scope": gate.LOCAL_024, "owner_contracts_unchanged": False}
        prior["inventory_sha256"] = write(old_dir / gate.INVENTORY, old_inventory)["sha256"]
        if collect:
            put("preserved_manifest", old_program)
            put("preserved_inventory", old_inventory)
            put("preserved_journal", prior)
        write(old_dir / gate.JOURNAL, prior)

    if scenario != "fresh":
        old_dir.mkdir()
        old_point = {"schema_version": 2, "previous_manifest_sha256": prior_manifest or "e" * 64,
                     "candidate_manifest_sha256": source["manifest_sha256"]}
        earlier = {**before, "active_build_id": prior_id if full else None, "previous_build_id": None}
        if prior_warning is not None:
            assert protected
            earlier.update(previous_build_id="9" * 64, session_id=hashlib.sha256(f"{label}:w23".encode()).hexdigest())
            old_point.update(retirement_approval_sha256="8" * 64, original_activation_json=json.dumps(earlier))
        prior_version = "0.2.3" if protected or flat_local else "0.2.4" if source["version"] == "0.2.5" else "0.2.9"
        prior = {**journal, "activation": {"previous": earlier, "candidate": before},
                 "request": {**req, "expected_build_id": source["build_id"], "session_id": old_session,
                             "program_root": str(install / ".r" / prior_id[:16] if full else install)},
                 "updated_at_ms": 11_000, "previous_version": prior_version, "candidate_version": source["version"],
                 "recovery_point": old_point}
        if full and not protected:
            prior_program = write(install / ".r" / prior_id[:16] / gate.MANIFEST, _program(prior_version, prior_id))
            old_point["previous_manifest_sha256"] = prior_program["sha256"]
        if full and source["version"] == "0.2.5" and target["version"] == "0.2.6":
            q1_session = hashlib.sha256(f"{label}:q1".encode()).hexdigest()
            earlier["session_id"] = q1_session
            q1 = _identity("0.2.4", prior_id)
            local = {**prior, "activation": {"previous": {**earlier, "active_build_id": None}, "candidate": earlier},
                     "request": {**req, "expected_build_id": prior_id, "session_id": q1_session},
                     "updated_at_ms": 10_000, "previous_version": "0.2.3", "candidate_version": "0.2.4",
                     "recovery_point": {"schema_version": 2, "previous_manifest_sha256": gate.W23_MANIFEST,
                                        "candidate_manifest_sha256": q1["manifest_sha256"]}}
            store_local(local, q1, gate.W23_BUILD, collect=False)
        if protected or flat_local:
            store_local(prior, source, prior_id, collect=True)
            if prior_warning is not None:
                _store_old_cleanup_warning(gate, live, install, prior, write, put_bytes, torn=prior_warning == "torn")
        else:
            write(old_dir / "owner.json", {"schema_version": 1, "request": prior["request"], "directory": live.stamp(old_dir)})
            write(old_dir / gate.JOURNAL, prior)
        put("prior_journal", prior)
    retirement = "not_requested"
    if full:
        inactive = install / ".r" / prior_id[:16]
        write(install / "active-release.json", before)
        state = gate.refusal_snapshot(live, install)
        put("before_refusal", {"schema_version": 1, "observed_ns": 11_990_000_000, "installation": str(install), "state": state})
        if refusal_effect:
            put_bytes(data / "system/maintenance-pending.next.json", b"unexpected intent after refusal")
        refused_state = gate.refusal_snapshot(live, install)
        offer = {"backup_session": str(old_dir), "backup_version": prior["previous_version"], "backup_build_id": prior_id,
                 "inactive_slot": str(inactive), "removes_p17_recovery": False, "confirmation_sha256": approval}
        plan = {"offer": offer, "prior_request": prior["request"], "raw_active": json.dumps(before),
                "current_manifest_sha256": source["manifest_sha256"], "candidate_build_id": target["build_id"],
                "candidate_manifest_sha256": target["manifest_sha256"], "inactive": {"path": str(inactive),
                    "identity": state["slots"][prior_id[:16]]["identity"],
                    "manifest_sha256": state["slots"][prior_id[:16]]["manifest"]["sha256"]}}
        if protected:
            plan["protected_backup_session"] = old_point["session"]
            plan["installation"], plan["data"] = old_point["installation"], old_point["data"]
            plan["inactive"].update(identity=old_point["previous_program"], manifest_sha256=old_point["previous_manifest_sha256"])
            offer["preserves_local_023_to_024_recovery"] = True
            if prior_warning is not None:
                offer["preserves_unresolved_cleanup"] = True
                plan["prior_evidence_sha256"] = _old_cleanup_binding(live, old_dir)
        preview["retention_offer"] = offer
        put("retention_intent", {"schema_version": 2, "new_session_id": identifier, "human_explicit_waiver": False, "plan": plan})
        retirement = "retained_protected" if protected else "retired"
        put("retention_result", {"schema_version": 1, "new_session_id": identifier, "confirmation_sha256": approval,
                                 "outcome": retirement, "error_code": None})
        parked = old_dir / "old-program" / ".r" / prior_id[:16] if protected else install.parent / "retired-inert"
        parked.parent.mkdir(parents=True, exist_ok=True)
        inactive.rename(parked)
    write(new_resource / gate.MANIFEST, _program(target["version"], target["build_id"]))
    put_bytes(new_resource / "yichen.exe", DESKTOP)
    session.mkdir()
    write(session / "owner.json", {"schema_version": 1, "request": req, "directory": live.stamp(session)})
    for name in samples:
        put_bytes(session / "old-data" / name, SAMPLE)
    put_bytes(session / "old-data" / relative, original_db)
    journal_sha = put("journal", journal)
    put("activation", after)
    put("preview", preview)
    put("before", old_witness)
    cold = {**old_witness, "desktop_pid": 24567, "build_id": target["build_id"], "manifest_sha256": target["manifest_sha256"],
            "selected": {"pid": 24567, "image": str(new_resource / "yichen.exe"), "native_data_root": str(data)},
            "setup_session_id": identifier, "journal_sha256": journal_sha, "inventory_sha256": inv_sha}
    if protected:
        cold["preserved_program"] = str(old_dir / "old-program" / ".r" / prior_id[:16])
    elif flat_local:
        cold["preserved_program"] = str(install)
    put("cold", cold)
    start = {"schema_version": 1, "session_id": identifier, "current_build_id": source["build_id"],
             "candidate_build_id": target["build_id"], "journal_path": str(journal_file), "outcome": "uncertain"}
    put("started", start)
    result = {**start, "outcome": "committed", "phase": gate.COMMITTED, "active_build_id": target["build_id"],
              "error_code": None, "backup_cleanup": "retained", "recovery_status": "committed",
              "retained_result_path": str(session / "installer-result.json"), "prior_backup_retirement": retirement}
    put("result", result)
    put("retained_result", result)
    for wrapper_name, retained_name in {"journal": gate.JOURNAL, "backup_inventory": gate.INVENTORY,
            "retained_result": "installer-result.json", "retention_intent": "retention-intent.json",
            "retention_result": "retention-result.json"}.items():
        if wrapper_name in refs:
            put_bytes(session / retained_name, (root / refs[wrapper_name]["path"]).read_bytes())
    put_bytes(install / "active-release.json", (root / refs["activation"]["path"]).read_bytes())
    with live.pin_image(setup["path"], setup=True) as stamp:
        setup_started = {"schema_version": 3, "pid": 222, "started_ns": 12_000_000_000, "image": str(setup["path"]),
                         "before_sha256": refs["before"]["sha256"],
                         "collector_sha256": gate.digest_file(Path(gate.__file__).with_name("collect-setup-rehearsal.py")),
                         "mode": "bound_update", "roots": roots, "image_stamp": stamp,
                         "source_manifest_sha256": source["manifest_sha256"],
                         "installation": str(install), "sha256": setup["sha256"], "resource_sample": resource_sample}
    put("setup_started", setup_started)
    put("setup_exit", {**setup_started, "exit_code": 0, "exited_ns": 12_003_000_000,
                       "resource_sample_after": gate.read_resource_sample(live)})
    spec_sha = put("notebook_probe", spec)
    if convert:
        source_db = data / relative
        put_bytes(source_db.parent / "pre-v3" / source_db.name, source_db.read_bytes())
    with sqlite3.connect(data / relative) as db:
        if convert:
            _convert_nb(db, notebook_version)
        version = 3 if convert else notebook_version
        added = spec["added"]
        _put_note(db, {**added, "operation_id": added["creation_operation_id"]}, "1970-01-01T00:00:12.004Z", version=version)
        _put_note(db, {**added, "operation_id": f"{op_prefix}-edit"}, "1970-01-01T00:00:12.005Z", revision=2, body="A first edit.", version=version)
        _put_note(db, added, "1970-01-01T00:00:12.006Z", revision=3, version=version,
                  body=f"After upgrading YiChen, I wrote and reopened this note. {new_id}")
    db.close()
    note = gate.read_notebook_probe(live, data, spec)
    notebook_process = {"schema_version": 2, "exit_code": 0, "installation": str(install),
                        "collector_sha256": setup_started["collector_sha256"],
                        "image_pin": live.file(new_resource / "yichen.exe", limit=1024, pin=True),
                        "image": str(new_resource / "yichen.exe"), "build_id": target["build_id"],
                        "manifest_sha256": target["manifest_sha256"], "probe_sha256": spec_sha, "sample": note,
                        "resource_sample": gate.read_resource_sample(live)}
    def record_launch(name, pid, parent, start):
        launch = {"mode": "cold_root", "roots": roots, "setup_exit_sha256": refs["setup_exit"]["sha256"],
                  "root_image_pin": live.file(install / "yichen.exe", limit=1024, pin=True),
                  "root_manifest_sha256": base_sha, "activation_sha256": refs["activation"]["sha256"],
                  "parent": {"pid": parent, "image": str(install / "yichen.exe"), "exit_code": 0,
                             "started_ns": start - 2000, "exited_ns": start + 2000},
                  "child_parent_pid": parent, "bound_ns": start + 3000, "job_drained_ns": start + 2_001_000,
                  "ready": {"pid": pid, "data_root": str(data), "identity_digest": owner_digest, "phase": "normal_ready",
                            "worker_mode": "normal", "identity_epoch": 1, "worker_generation": 1, "observed_ns": start + 4000}}
        put(name, {**notebook_process, "pid": pid, "started_ns": start, "exited_ns": start + 2_000_000,
                   "root_launch": launch})

    record_launch("notebook_write", 23117, 8001, 12_004_000_000)
    record_launch("notebook_reopen", cold["desktop_pid"], 8002, 12_007_000_000)
    milestones = [("update_scope_bound", "passed", "", "none", ""),
                  ("update_preview_projection", "passed", "", "none", "")]
    if full:
        milestones.extend(("update_retention_consent", status, "", "wrapper" if status == "cancelled" else "none",
                           "installer.retention_confirmation_declined" if status == "cancelled" else "") for status in consent)
    milestones.extend((("update_helper", "started", "", "none", ""), ("update_result_projection", "observed", "0", "helper", "")))
    ini = "[diagnostic]\nschema_version=1\npid=222\nevidence_role=observation_only\n"
    ini += "".join(f"[event_{idx}]\nstage={stage}\nstatus={status}\nmode=update\nhelper_exit={code}\nerror_code={error}\ncode_source={kind}\n"
                   for idx, (stage, status, code, kind, error) in enumerate(milestones, 1))
    if full:
        stop = ini.find("[event_", ini.find("status=cancelled")) if "status=cancelled" in ini else ini.find("[event_2]")
        prefix = ini[:stop].encode("utf-16")
        refs["refusal_diagnostic"] = _pin(put_bytes(evidence / "refusal-diagnostic.ini", prefix))
        put("after_refusal", {"schema_version": 1, "installation": str(install), "observed_ns": 12_001_000_000,
                              "pid": setup_started["pid"], "diagnostic_sha256": _stamp(prefix)["sha256"], "state": refused_state})
    ini += f"[final]\nbusiness_exit=0\nevent_count={len(milestones)}\ncomplete=true\n"
    refs["setup_diagnostic"] = _pin(asset(root, (evidence / "setup-diagnostic.ini").relative_to(root).as_posix(), ini.encode("utf-16")))
    return {"source_build_id": source["build_id"], "scenario": scenario, "installation": str(install), "artifacts": refs}


def _verify(fixture, case):
    gate, root, source, target, setup, descriptor, _ = fixture
    ref = _pin(record(root, ".validation/rehearsal/review.json", {"schema_version": 2, "kind": gate.KIND,
        "target": target, "setup_sha256": setup["sha256"], "setup_descriptor_sha256": descriptor, "cases": [case]}))
    return gate.verify(root, ref, [({}, source)], target, setup, descriptor)


def _verify_case(fixture, case):
    gate, root, source, target, setup, descriptor, _ = fixture
    return gate._case(root, root / ".validation/rehearsal", case, source, target, setup, descriptor,
                      gate.digest_file(Path(gate.__file__).with_name("collect-setup-rehearsal.py")))


def _q1_to_026(rehearsal, monkeypatch):
    gate, root, _, _, setup, descriptor, stamp = rehearsal
    archive = importlib.import_module("prepare-signed-update")
    previous = _identity("0.2.4", archive.PUBLIC_024_BUILD)
    monkeypatch.setattr(archive, "PUBLIC_024_MANIFEST", previous["manifest_sha256"])
    return gate, root, previous, _identity("0.2.6", "7" * 64), setup, descriptor, stamp


def _notebook_case(fixture, case):
    gate, root, _, target, *_ = fixture
    refs = case["artifacts"]
    install = Path(case["installation"])
    live = gate.ReadOnlySetup(root, install)

    def get(name):
        return json.loads((root / refs[name]["path"]).read_bytes())

    spec = get("notebook_probe")
    relative, _ = gate.notebook_probe(spec)
    current = install / "data" / relative

    def verify():
        inventory = {row["path"]: row for row in get("backup_inventory")["inventory"]["data"]}
        after = get("activation")
        session = install / ".yu" / f"u-{after['session_id']}"
        gate._verify_notebook(live, install, session, get, refs, target, after, inventory)

    def resample():
        sample = gate.read_notebook_probe(live, install / "data", spec)
        for name in ("notebook_write", "notebook_reopen"):
            _change(root, case, name, lambda row: row.update(sample=sample))
        return sample

    return current, verify, resample


@pytest.mark.parametrize("version", [1, 2])
def test_026_preserves_nonempty_business_tables_and_allows_a_new_checkpoints_key(rehearsal, monkeypatch, version):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    case = make_case(fixture, "all-old-business-rows", scenario="fresh", notebook_version=version)
    current, verify, resample = _notebook_case(fixture, case)
    with sqlite3.connect(current) as db:
        intent, = db.execute("SELECT recovery_intent FROM checkpoints_v3 WHERE draft_id='existing-draft'").fetchone()
        assert (intent is None) if version == 1 else json.loads(intent)["operation_id"] == "unconfirmed-office-op"
        payload, = db.execute("SELECT payload FROM documents_v3 WHERE id='new-note'").fetchone()
        db.execute("INSERT INTO checkpoints_v3 VALUES('new-draft','test-instance','new-note',1,3,1,?,NULL)", (payload,))
    db.close()
    rows = resample()["row_counts"]
    assert {key: rows[key] for key in ("documents", "templates", "checkpoints")} == {
        "documents": 3, "templates": 1, "checkpoints": 2}
    assert rows["receipt_chunks"] > 0
    verify()
    if version == 1:
        # Adding the column does not authorize filling it with even a JSON null string.
        with sqlite3.connect(current) as db:
            db.execute("UPDATE checkpoints_v3 SET recovery_intent='null' WHERE draft_id='existing-draft'")
        db.close()
        resample()
        with pytest.raises(ValueError, match="notebook_cold_unproved"):
            verify()


@pytest.mark.parametrize(("boundary", "mutation"), [
    ("archive", "UPDATE documents SET payload=payload || ' ' WHERE id='second-note'"),
    ("archive", "DELETE FROM templates WHERE id='existing-template'"),
    ("archive", "UPDATE checkpoints SET rowid=rowid+10 WHERE draft_id='existing-draft'"),
    ("active", "DELETE FROM documents_v3 WHERE id='second-note'"),
    ("active", "UPDATE documents_v3 SET kind='paged' WHERE id='second-note'"),
    ("active", "UPDATE templates_v3 SET revision=revision+1 WHERE id='existing-template'"),
    ("active", "DELETE FROM checkpoints_v3 WHERE draft_id='existing-draft'"),
    ("active", "UPDATE checkpoints_v3 SET recovery_intent=NULL WHERE draft_id='existing-draft'"),
    ("active", "PRAGMA application_id=23118"),
])
def test_026_cannot_readmit_mutated_business_rows_from_matching_cold_witnesses(rehearsal, monkeypatch, boundary, mutation):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    case = make_case(fixture, "migrate-business-rows", scenario="fresh")
    current, verify, resample = _notebook_case(fixture, case)
    path = current.parent / "pre-v3" / current.name if boundary == "archive" else current
    with sqlite3.connect(path) as db:
        db.execute(mutation)
    db.close()
    if boundary == "active":
        # Both reports agree with the modified active DB; the prior cold image still rejects it.
        resample()
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        verify()


@pytest.mark.parametrize(("boundary", "mutation"), [
    ("archive", "DROP TABLE templates; CREATE VIEW templates AS SELECT 'existing-template' AS id,1 AS revision,'{}' AS payload"),
    ("active", "DROP TABLE checkpoints_v3; CREATE VIEW checkpoints_v3 AS SELECT * FROM documents_v3"),
    ("active", "ALTER TABLE documents_v3 DROP COLUMN kind"),
])
def test_026_requires_real_notebook_schema_even_with_unchanged_selected_receipts(rehearsal, monkeypatch, boundary, mutation):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    case = make_case(fixture, "real-notebook-schema", scenario="fresh")
    current, verify, _ = _notebook_case(fixture, case)
    path = current.parent / "pre-v3" / current.name if boundary == "archive" else current
    with sqlite3.connect(path) as db:
        db.executescript(mutation)
    db.close()
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        verify()


def test_a_predecessor_draft_for_the_new_id_is_not_a_fresh_note(rehearsal):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "existing-new-id-draft")
    current, _, _ = _notebook_case(rehearsal, case)
    refs = case["artifacts"]
    spec = json.loads((root / refs["notebook_probe"]["path"]).read_bytes())
    install = Path(case["installation"])
    relative, _ = gate.notebook_probe(spec)
    session_id = json.loads((root / refs["activation"]["path"]).read_bytes())["session_id"]
    baseline = install / ".yu" / f"u-{session_id}" / "old-data"
    with sqlite3.connect(current) as db:
        document, = db.execute("SELECT payload FROM documents WHERE id='new-note'").fetchone()
    db.close()
    with sqlite3.connect(baseline / relative) as db:
        draft = {**json.loads(document), "revision": 0, "updatedAt": ""}
        db.execute("INSERT INTO checkpoints VALUES('existing-unsaved','old-instance','new-note',1,NULL,1,?,NULL)",
                   (json.dumps(draft),))
    db.close()
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        gate.read_notebook_probe(gate.ReadOnlySetup(root, install), baseline, spec, baseline=True)


def test_new_notebook_sample_binds_non_selected_rows_between_the_two_cold_reads(rehearsal):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "readback-table-parity")
    current, verify, _ = _notebook_case(rehearsal, case)
    install = Path(case["installation"])
    spec = json.loads((root / case["artifacts"]["notebook_probe"]["path"]).read_bytes())
    prior_sample = json.loads((root / case["artifacts"]["notebook_write"]["path"]).read_bytes())["sample"]
    with sqlite3.connect(current) as db:
        db.execute("INSERT INTO templates VALUES('extra-template',1,?)", (json.dumps(
            {"id": "extra-template", "name": "Separate template", "content": {"main": []}}),))
    db.close()
    after_sample = gate.read_notebook_probe(gate.ReadOnlySetup(root, install), install / "data", spec)
    assert prior_sample["history_sha256"] == after_sample["history_sha256"]
    assert prior_sample["contents_sha256"] != after_sample["contents_sha256"]
    _change(root, case, "notebook_reopen", lambda row: row.update(sample=after_sample))
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        verify()


@pytest.mark.parametrize("drop_prior_document", [False, True])
def test_the_v3_notebook_gate_checks_all_rows_on_two_successive_later_hops(rehearsal, monkeypatch, drop_prior_document):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    previous = make_case(fixture, "initial-026-notebook", scenario="fresh")
    database, verify, _ = _notebook_case(fixture, previous)
    verify()
    for version, build in (("0.2.7", "8" * 64), ("0.2.8", "9" * 64)):
        gate, root, _, prior, setup, descriptor, stamp = fixture
        fixture = gate, root, prior, _identity(version, build), setup, descriptor, stamp
        next_case = make_case(fixture, f"next-notebook-{version}", scenario="fresh",
                              notebook_version=3, notebook_seed=database.read_bytes())
        database, verify, resample = _notebook_case(fixture, next_case)
        if version == "0.2.8" and drop_prior_document:
            with sqlite3.connect(database) as db:
                # Leave the 027 operation history intact, but delete its former new document.
                db.execute("DELETE FROM documents_v3 WHERE id='new-note-0.2.7'")
            db.close()
            resample()
            with pytest.raises(ValueError, match="notebook_cold_unproved"):
                verify()
        else:
            verify()


def test_notebook_rejects_an_oversized_business_table_instead_of_sampling(rehearsal, monkeypatch):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "owner-table-budget")
    current, _, resample = _notebook_case(rehearsal, case)
    monkeypatch.setattr(importlib.import_module("release_notebook_probe"), "MAX_ROWS", 8)
    with sqlite3.connect(current) as db:
        db.executemany("INSERT INTO templates VALUES(?,1,'{}')", ((f"template-{i}",) for i in range(8)))
    db.close()
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        resample()


@pytest.mark.parametrize("fault", ["backup_owner", "lost_old_key", "backup_lost_old_key", "old_claim",
                                   "wrong_document", "changed_raw_history", "unchunked"])
def test_local_upgrade_rejects_a_substitute_pre_v3_and_non_sampled_history(rehearsal, monkeypatch, fault):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    gate, root, *_ = fixture
    case = make_case(fixture, fault, scenario="fresh")
    install = Path(case["installation"])
    spec = json.loads((root / case["artifacts"]["notebook_probe"]["path"]).read_bytes())
    current = install / "data" / gate.notebook_probe(spec)[0]
    archived = current.parent / "pre-v3" / current.name
    with sqlite3.connect(archived if fault.startswith("backup") else current) as db:
        if fault == "backup_owner":
            db.execute("UPDATE owner SET person=?", ("1" * 64,))
        elif fault == "lost_old_key":
            db.execute("DELETE FROM operations_v3 WHERE id='other-old-key'")
        elif fault == "backup_lost_old_key":
            db.execute("DELETE FROM operations WHERE id='other-old-key'")
        elif fault == "old_claim":
            db.execute("UPDATE owner SET version=2")
        elif fault == "wrong_document":
            db.execute("UPDATE documents_v3 SET payload='{}' WHERE id='old-note'")
        elif fault == "unchunked":
            packed = db.execute("SELECT result FROM operations_v3 WHERE id='old-op'").fetchone()[0]
            old = importlib.import_module("release_notebook_probe").receipt_bytes(db, packed, 3)
            db.execute("UPDATE operations_v3 SET result=? WHERE id='old-op'", (old.decode(),))
        else:
            db.execute("UPDATE operations_v3 SET result=result || ' ' WHERE id='other-old-key'")
    db.close()
    if fault in {"lost_old_key", "changed_raw_history", "unchunked"}:
        # Even mutually consistent post-install evidence cannot erase a historical key.
        sample = gate.read_notebook_probe(gate.ReadOnlySetup(root, install), install / "data", spec)
        for name in ("notebook_write", "notebook_reopen"):
            _change(root, case, name, lambda row: row.update(sample=sample))
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        _verify_case(fixture, case)


@pytest.mark.parametrize("fault", [None, "old_blob", "hash", "order", "missing", "bad_chunk", "huge", "invalid_utf8"])
def test_independent_v3_rehearsal_reader_verifies_each_block_and_the_original_bytes(rehearsal, fault):
    reader = importlib.import_module("release_notebook_probe")
    db = sqlite3.connect(":memory:")
    try:
        db.execute("CREATE TABLE receipt_chunks(digest BLOB PRIMARY KEY, bytes BLOB) WITHOUT ROWID")
        blocks = [b"a" * 32768, b"b" * 32768, b"tail" if fault != "invalid_utf8" else bytes([255])]
        raw = b"".join(blocks)
        ids = [hashlib.sha256(block).digest() for block in blocks]
        db.executemany("INSERT INTO receipt_chunks VALUES (?,?)", zip(ids, blocks))
        if fault == "missing":
            db.execute("DELETE FROM receipt_chunks WHERE digest=?", (ids[1],))
        elif fault == "bad_chunk":
            db.execute("UPDATE receipt_chunks SET bytes=? WHERE digest=?", (blocks[0], ids[1]))
        elif fault == "order":
            ids[0], ids[1] = ids[1], ids[0]
        size = 2**32 - 1 if fault == "huge" else len(raw)
        whole = hashlib.sha256(b"wrong" if fault == "hash" else raw).digest()
        packed = b"YNBR\x01" + size.to_bytes(4, "little") + whole + b"".join(ids)
        if fault:
            with pytest.raises(ValueError):
                reader.receipt_bytes(db, packed, 2 if fault == "old_blob" else 3)
        else:
            assert reader.receipt_bytes(db, packed, 3) == raw
    finally:
        db.close()


@pytest.mark.parametrize("fault", ["backup", "helper", "same_bytes_certificate", "rewrite_refusal", "wrong_session"])
def test_full_a25_keeps_original_flat_q1_across_decline_and_commit(rehearsal, monkeypatch, fault):
    gate, root, q1, target, setup, descriptor, stamp = _q1_to_026(rehearsal, monkeypatch)
    archive = importlib.import_module("prepare-signed-update")
    a25 = _identity("0.2.5", archive.PUBLIC_025_BUILD)
    monkeypatch.setattr(archive, "PUBLIC_025_MANIFEST", a25["manifest_sha256"])
    monkeypatch.setattr(gate, "W23_MANIFEST", _identity("0.2.3", gate.W23_BUILD)["manifest_sha256"])
    fixture = gate, root, a25, target, setup, descriptor, stamp
    case = make_case(fixture, "full-a25", scenario="full_slots", prior_id=q1["build_id"],
                     prior_manifest=q1["manifest_sha256"])
    install = Path(case["installation"])
    prior = json.loads((root / case["artifacts"]["prior_journal"]["path"]).read_bytes())
    local = gate._session(install, prior["activation"]["previous"]["session_id"])
    if fault == "backup":
        (local / "old-data/postgres/cluster/PG_VERSION").write_bytes(b"18\n")
    elif fault == "helper":
        (local / "local-023-to-024-recovery/yichen-updater.exe").write_bytes(b"wrong")
    elif fault == "same_bytes_certificate":
        path = local / "owned-old-data.json"
        path.rename(local / "old-certificate")
        path.write_bytes((local / "old-certificate").read_bytes())
    elif fault == "rewrite_refusal":
        for stage in ("before_refusal", "after_refusal"):
            _change(root, case, stage, lambda row: row["state"].pop("local_protection", None))
    else:
        local.rename(local.with_name("u-" + "9" * 64))
    with pytest.raises(ValueError, match="live_|refusal_unproved|protected_ancestry"):
        gate._case(root, root / ".validation/rehearsal", case, a25, target, setup, descriptor,
                   gate.digest_file(Path(gate.__file__).with_name("collect-setup-rehearsal.py")))


@pytest.mark.parametrize(("fault", "error"), [
    (None, None), ("fresh_only", "setup_coverage_incomplete"), ("no_prior", "raw_artifacts_required"),
    ("no_consent", "retention_unproved"), ("wrong_old_selection", "prior_actual_commit_unproved"),
    ("changed_marker", "same_owner_or_data_unproved"), ("pending", "cold_process_unproved"),
    ("wrong_setup", "setup_process_unproved"), ("wrong_setup_result", "setup_result_unproved"),
    ("no_wrapper_consent", "installer_diagnostic_unproved"),
])
def test_release_requires_real_two_slot_chronology_and_unchanged_owner_fixture(rehearsal, fault, error):
    _, root, _, _, _, _, _ = rehearsal
    case = make_case(rehearsal, "hops", scenario="fresh" if fault == "fresh_only" else "full_slots")
    faults = {"no_consent": ("retention_intent", "human_explicit_waiver", True),
              "wrong_old_selection": ("prior_journal", "activation", {}),
              "changed_marker": ("cold", "pins", {}),
              "pending": ("cold", "pending_present", True),
              "wrong_setup": ("setup_started", "sha256", "e" * 64),
              "wrong_setup_result": ("retained_result", "outcome", "blocked")}
    if fault == "no_prior":
        del case["artifacts"]["prior_journal"]
    if fault in faults:
        artifact_name, key, change = faults[fault]
        path = case["artifacts"][artifact_name]["path"]
        value = json.loads((root / path).read_bytes())
        value[key] = change
        case["artifacts"][artifact_name] = _pin(record(root, path, value))
    if fault == "no_wrapper_consent":
        path = case["artifacts"]["setup_diagnostic"]["path"]
        diagnostic = (root / path).read_text(encoding="utf-16").replace("update_retention_consent", "completed")
        case["artifacts"]["setup_diagnostic"] = _pin(asset(root, path, diagnostic.encode("utf-16")))
    if error:
        with pytest.raises(ValueError, match=error):
            _verify(rehearsal, case)
    else:
        assert _verify(rehearsal, case)["setup_cases"] == [{"source_build_id": case["source_build_id"], "scenario": "full_slots"}]


@pytest.mark.parametrize("leftover", ["slot", "backup"])
def test_retired_record_does_not_prove_actual_rotation(rehearsal, leftover):
    case = make_case(rehearsal, "rotation")
    gate, root, *_ = rehearsal
    install = Path(case["installation"])
    prior = json.loads((root / case["artifacts"]["prior_journal"]["path"]).read_bytes())
    if leftover == "slot":
        (install / ".r" / ("6" * 16)).mkdir()
    else:
        (gate._session(install, prior["request"]["session_id"]) / "old-data").mkdir()
    with pytest.raises(ValueError, match="retirement_incomplete|live_member_changed"):
        _verify(rehearsal, case)


def test_protected_local_024_requires_original_cold_backup_and_parked_program(rehearsal, monkeypatch):
    gate, root, source, target, setup, descriptor, stamp = rehearsal
    source = _identity("0.2.4", source["build_id"])
    fixture = gate, root, source, target, setup, descriptor, stamp
    # Deliberately inert prior manifest; no W23 sealed bytes are read in a Python fixture.
    manifest = _program("0.2.3", gate.W23_BUILD)
    before = record(root, ".validation/isolated-w23.json", manifest)
    monkeypatch.setattr(gate, "W23_MANIFEST", before["sha256"])
    case = make_case(fixture, "protected", scenario="protected_local_024", prior_id=gate.W23_BUILD, prior_manifest=before["sha256"])
    assert _verify(fixture, case)["setup_cases"][0]["scenario"] == "protected_local_024"
    path = case["artifacts"]["preserved_inventory"]["path"]
    broken = json.loads((root / path).read_bytes())
    broken["data_scope"] = "changed"
    case["artifacts"]["preserved_inventory"] = _pin(record(root, path, broken))
    with pytest.raises(ValueError, match="preserved_original_bytes_changed"):
        _verify(fixture, case)


def test_026_matrix_needs_only_the_three_exact_q1_direct_histories(rehearsal, monkeypatch):
    gate, root, _, target, setup, descriptor, stamp = rehearsal
    archive = importlib.import_module("prepare-signed-update")
    q1 = _identity("0.2.4", archive.PUBLIC_024_BUILD)
    a25 = _identity("0.2.5", archive.PUBLIC_025_BUILD)
    target = _identity("0.2.6", target["build_id"])
    monkeypatch.setattr(archive, "PUBLIC_024_MANIFEST", q1["manifest_sha256"])
    monkeypatch.setattr(archive, "PUBLIC_025_MANIFEST", a25["manifest_sha256"])
    fixture_q1 = gate, root, q1, target, setup, descriptor, stamp
    fixture_a25 = gate, root, a25, target, setup, descriptor, stamp
    manifest = record(root, ".validation/isolated-w23.json", _program("0.2.3", gate.W23_BUILD))
    monkeypatch.setattr(gate, "W23_MANIFEST", manifest["sha256"])
    cases = [make_case(fixture_q1, "fresh-q1", scenario="fresh"),
             make_case(fixture_q1, "protected-q1", scenario="protected_local_024",
                       prior_id=gate.W23_BUILD, prior_manifest=manifest["sha256"]),
             make_case(fixture_a25, "upgraded-a25", scenario="upgraded", prior_id=q1["build_id"],
                       prior_manifest=q1["manifest_sha256"]),
             make_case(fixture_a25, "full-a25", scenario="full_slots", prior_id=q1["build_id"],
                       prior_manifest=q1["manifest_sha256"]),
             make_case(fixture_a25, "fresh-a25", scenario="fresh"),
             make_case(fixture_q1, "upgraded-q1", scenario="upgraded",
                       prior_id=gate.W23_BUILD, prior_manifest=manifest["sha256"])]

    def verify(candidate_cases, sources=(q1, a25)):
        ref = _pin(record(root, ".validation/rehearsal/review.json", {"schema_version": 2, "kind": gate.KIND,
            "target": target, "setup_sha256": setup["sha256"], "setup_descriptor_sha256": descriptor,
            "cases": candidate_cases}))
        return gate.verify(root, ref, [({}, source) for source in sources], target, setup, descriptor)

    required = [cases[0], cases[1], cases[5]]
    verified = verify(required)
    assert verified["setup_cases"] == [
        {"source_build_id": q1["build_id"], "scenario": role}
        for role in ("fresh", "protected_local_024", "upgraded")
    ]
    assert verified["online_origin"]["installation"] == cases[5]["installation"]
    assert verified["online_origin"]["local_protection"]["local_journal"]["sha256"] == (
        cases[5]["artifacts"]["prior_journal"]["sha256"])
    assert verified["protected_origin"]["installation"] == cases[1]["installation"]
    origin = verified["protected_origin"]
    original_session = Path(cases[1]["installation"]) / ".yu" / f"u-{origin['local_session_id']}"
    assert origin["schema_version"] == 2
    assert Path(origin["archive"]["path"]) == original_session / "old-program" / ".r" / gate.W23_BUILD[:16]
    assert verified["protected_origin"]["records"]["local_data_certificate"]["sha256"] == (
        cases[1]["artifacts"]["prior_data_certificate"]["sha256"])
    # A previously valid A25 fixture remains readable but cannot count toward
    # this delivery, as a substitute or as extra accepted coverage.
    _verify_case(fixture_a25, cases[3])
    for invalid in (cases, [cases[4], *required[1:]], [required[0], required[0], required[2]],
                    [{**required[0], "scenario": "full_slots"}, *required[1:]],
                    *(required[:i] + required[i + 1:] for i in range(len(required)))):
        with pytest.raises(ValueError, match=gate.LOCAL_026_COVERAGE):
            verify(invalid)
    with pytest.raises(ValueError, match=gate.LOCAL_026_COVERAGE):
        verify(required, ({**q1, "manifest_sha256": "0" * 64}, a25))


@pytest.mark.parametrize(("fault", "error"), [
    ("intermediate_a25", "source_state_unproved"),
    ("missing_certificate", "raw_artifacts_required"),
    ("fake_slot", "flat_w23_to_q1_commit_required"),
    ("wrong_root", "local_024_point_not_preserved"),
    ("unexpected_retirement", "live_member_changed"),
    ("recovery_changed", "live_member_changed"),
    ("backup_changed", "live_member_changed"),
])
def test_flat_w23_to_q1_direct_requires_live_untouched_recovery(rehearsal, monkeypatch, fault, error):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    gate, root, *_ = fixture
    w23 = _identity("0.2.3", gate.W23_BUILD)
    monkeypatch.setattr(gate, "W23_MANIFEST", w23["manifest_sha256"])
    case = make_case(fixture, "single-q1", scenario="upgraded", prior_id=gate.W23_BUILD,
                     prior_manifest=w23["manifest_sha256"])
    install = Path(case["installation"])
    prior = json.loads((root / case["artifacts"]["prior_journal"]["path"]).read_bytes())
    session = install / ".yu" / ("u-" + prior["request"]["session_id"])
    if fault == "intermediate_a25":
        _change(root, case, "preview", lambda row: row.update(current_version="0.2.5"))
    elif fault == "missing_certificate":
        del case["artifacts"]["prior_data_certificate"]
    elif fault == "fake_slot":
        _change(root, case, "prior_journal",
                lambda row: row["recovery_point"].update(previous_program_certificate_sha256="a" * 64))
    elif fault == "wrong_root":
        _change(root, case, "cold", lambda row: row.update(preserved_program=str(session / "old-program")))
    elif fault == "unexpected_retirement":
        after = json.loads((root / case["artifacts"]["activation"]["path"]).read_bytes())
        (install / ".yu" / ("u-" + after["session_id"]) / "retention-intent.json").write_bytes(b"{}")
    elif fault == "recovery_changed":
        (session / "local-023-to-024-recovery/yichen-updater.exe").write_bytes(b"wrong")
    else:
        (session / "old-data/postgres/cluster/PG_VERSION").write_bytes(b"18\n")
    with pytest.raises(ValueError, match=error):
        _verify_case(fixture, case)


@pytest.mark.parametrize(("consent", "accepted"), [(('cancelled', 'passed'), True),
    (('passed',), False), (('cancelled',), False), (('passed', 'cancelled'), False)])
def test_setup_uses_the_latest_valid_retention_consent(rehearsal, consent, accepted):
    case = make_case(rehearsal, "consent", consent=consent)
    if accepted:
        assert _verify(rehearsal, case)["setup_cases"][0]["scenario"] == "full_slots"
    else:
        with pytest.raises(ValueError, match="(setup_wrapper_sequence_unproved|refusal_unproved)"):
            _verify(rehearsal, case)


@pytest.mark.parametrize("error", ["missing_install", "outside_install", "aliased_result", "missing_old_manifest",
                                   "pending", "changed_selector", "lost_prior_commit", "lost_new_backup_member"])
def test_a_setup_readback_needs_distinct_receipts_and_original_isolated_installation(rehearsal, error):
    gate, root, source, *_ = rehearsal
    case = make_case(rehearsal, "live")
    install = Path(case["installation"])
    if error == "outside_install":
        case["installation"] = "A:/do-not-open/other/i"
    elif error == "missing_install":
        install.rename(install.with_name("elsewhere"))
    elif error == "aliased_result":
        case["artifacts"]["retained_result"] = case["artifacts"]["result"]
    elif error == "missing_old_manifest":
        manifest = install / ".r" / source["build_id"][:16] / gate.MANIFEST
        manifest.rename(manifest.with_name("removed.json"))
    elif error == "pending":
        (install / "data/system/maintenance-pending.json").write_bytes(b"unexpected pending")
    elif error == "lost_prior_commit":
        before = json.loads((root / case["artifacts"]["journal"]["path"]).read_bytes())["activation"]["previous"]
        journal = install / ".yu" / f"u-{before['session_id']}" / gate.JOURNAL
        journal.rename(journal.with_name("missing.json"))
    elif error == "lost_new_backup_member":
        new = json.loads((root / case["artifacts"]["journal"]["path"]).read_bytes())["request"]["session_id"]
        marker = install / ".yu" / f"u-{new}" / "old-data/qa-setup-rehearsal/sample.bin"
        marker.rename(marker.with_name("missing.bin"))
    else:
        (install / "active-release.json").write_bytes(b"other install")
    with pytest.raises(ValueError, match="(live_installation_unproved|live_member_changed|reused_artifact_path)"):
        _verify(rehearsal, case)


@pytest.mark.parametrize("error", ["copied_protected_tree", "missing_member", "tampered_pg_version", "hardlink_handoff", "wrong_owner",
                                   "legacy_root_archive", "selector_in_old_program", "next_selector_in_old_program",
                                   "other_session_archive", "legacy_cold_path"])
def test_protected_report_cannot_replace_live_original_material(rehearsal, monkeypatch, error):
    gate, root, source, target, setup, descriptor, stamp = rehearsal
    fixture = gate, root, _identity("0.2.4", source["build_id"]), target, setup, descriptor, stamp
    digest = _identity("0.2.3", gate.W23_BUILD)["manifest_sha256"]
    monkeypatch.setattr(gate, "W23_MANIFEST", digest)
    case = make_case(fixture, "original", scenario="protected_local_024", prior_id=gate.W23_BUILD, prior_manifest=digest)
    material = next(path for path in (Path(case["installation"]) / ".yu").glob("u-*/old-data"))
    session = material.parent
    install = Path(case["installation"])
    parked = session / "old-program" / ".r" / gate.W23_BUILD[:16]
    expected_error = "live_(protected_identity_unproved|member_changed|installation_unproved)"
    if error == "copied_protected_tree":
        import shutil
        substitute = session / "substitute"
        parked.rename(substitute)
        shutil.copytree(substitute, parked)
    elif error == "missing_member":
        member = parked / gate.HELPER
        member.rename(member.with_name("removed.exe"))
    elif error == "tampered_pg_version":
        (material / "postgres/cluster/PG_VERSION").write_bytes(b"99\n")
    elif error == "hardlink_handoff":
        helper = session / "local-023-to-024-recovery/yichen-updater.exe"
        try:
            os.link(helper, session / "hardlink.exe")
        except PermissionError as error:
            pytest.skip(f"Windows sandbox denied creation of the inert hardlink: winerror={error.winerror}")
    elif error == "legacy_root_archive":
        old_root_slot = session / ".r" / parked.name
        old_root_slot.parent.mkdir()
        parked.rename(old_root_slot)
        expected_error = "live_member_changed"
    elif error in {"selector_in_old_program", "next_selector_in_old_program"}:
        old_program = parked.parent.parent
        selector_name = "active-release.json" if error == "selector_in_old_program" else "active-release.next.json"
        pointer = {"schema_version": 2, "active_build_id": gate.W23_BUILD, "base_build_id": "2" * 64,
                   "previous_build_id": None, "session_id": "7" * 64, "installation_root": str(old_program),
                   "data_root": str(install / "data")}
        record(root, (old_program / selector_name).relative_to(root).as_posix(), pointer)
        expected_error = "live_protected_archive_layout_unproved"
    elif error == "other_session_archive":
        foreign = session.with_name("u-" + "9" * 64) / "old-program" / ".r" / parked.name
        foreign.parent.mkdir(parents=True)
        parked.rename(foreign)
        expected_error = "live_protected_archive_layout_unproved"
    elif error == "legacy_cold_path":
        _change(root, case, "cold", lambda row: row.update(preserved_program=str(session / ".r" / parked.name)))
        expected_error = "local_024_point_not_preserved"
    else:
        (session / "owner.json").write_bytes(b"{}")
    with pytest.raises(ValueError, match=expected_error):
        _verify(fixture, case)


def test_hashes_the_parked_250_mib_desktop_with_its_exact_original_size(rehearsal):
    gate, root, _, _, _, _, _ = rehearsal
    files = []

    class Probe:
        def file(self, path, **limits):
            files.append((path, limits))

    manifest = _program("0.2.3", gate.W23_BUILD)
    desktop, helper = manifest["program_files"]
    desktop["size_bytes"] = 262133248
    gate._verify_parked_executables(Probe(), root, manifest)
    assert files[0] == (root / "yichen.exe", {"limit": 2**31 - 1, "size": 262133248, "expected_sha": desktop["sha256"]})
    assert files[1][1] == {"limit": 128 << 20, "size": len(UPDATER), "expected_sha": helper["sha256"]}


def _change(root, case, artifact, change):
    path = case["artifacts"][artifact]["path"]
    value = json.loads((root / path).read_bytes())
    change(value)
    case["artifacts"][artifact] = _pin(record(root, path, value))


@pytest.mark.parametrize("fault", ["none", "torn", "invented_flag", "forged_refusal", "omitted_flag", "wrong_binding",
                                   "wrong_old_approval", "replaced_old_result", "lost_retiring_slot", "changed_older_backup"])
def test_combined_q1_protection_requires_preserved_cleanup_warning(rehearsal, monkeypatch, fault):
    fixture = _q1_to_026(rehearsal, monkeypatch)
    gate, root, *_ = fixture
    monkeypatch.setattr(gate, "W23_MANIFEST", _identity("0.2.3", gate.W23_BUILD)["manifest_sha256"])
    warning = None if fault in {"invented_flag", "forged_refusal"} else "torn" if fault == "torn" else "warning"
    case = make_case(fixture, "combined", scenario="protected_local_024", prior_id=gate.W23_BUILD,
                     prior_manifest=gate.W23_MANIFEST, prior_warning=warning)
    refs, install = case["artifacts"], Path(case["installation"])
    journal = json.loads((root / refs["journal"]["path"]).read_bytes())
    prior = json.loads((root / refs["prior_journal"]["path"]).read_bytes())
    session = gate._session(install, journal["request"]["session_id"])
    local = gate._session(install, prior["request"]["session_id"])
    if fault in {"none", "torn"}:
        _, _, origin = _verify_case(fixture, case)
        before = json.loads((root / refs["before_refusal"]["path"]).read_bytes())
        assert origin["prior_cleanup_warning"] == before["state"]["prior_cleanup_warning"]
        assert ("retention-result.next.json" in origin["prior_cleanup_warning"]["controls"]) == (fault == "torn")
        return
    if fault in {"invented_flag", "forged_refusal", "omitted_flag", "wrong_binding"}:
        if fault == "wrong_binding":
            _change(root, case, "retention_intent", lambda row: row["plan"].update(prior_evidence_sha256="0" * 64))
        else:
            preserves = fault != "omitted_flag"
            _change(root, case, "preview", lambda row: row["retention_offer"].update(preserves_unresolved_cleanup=preserves))
            _change(root, case, "retention_intent", lambda row: row["plan"]["offer"].update(preserves_unresolved_cleanup=preserves))
        if fault == "forged_refusal":
            invented = {"prior_evidence_sha256": "1" * 64}
            for artifact in ("before_refusal", "after_refusal"):
                _change(root, case, artifact, lambda row: row["state"].update(prior_cleanup_warning=invented))
            _change(root, case, "retention_intent", lambda row: row["plan"].update(**invented))
        (session / "retention-intent.json").write_bytes((root / refs["retention_intent"]["path"]).read_bytes())
    elif fault == "lost_retiring_slot":
        (local / "retiring-slot").rename(install.parent / "removed-older-slot")
    elif fault == "changed_older_backup":
        older = gate._session(install, prior["activation"]["previous"]["session_id"])
        (older / "old-data").rename(install.parent / "removed-older-backup")
    else:
        path = local / "retention-result.json"
        raw = path.read_bytes()
        if fault == "replaced_old_result":
            path.rename(path.with_name("original-result.json"))
            path.write_bytes(raw)
        else:
            path.write_bytes(json.dumps({**json.loads(raw), "confirmation_sha256": "0" * 64}).encode())
    with pytest.raises(ValueError, match=gate.PRIOR_WARNING):
        _verify_case(fixture, case)


@pytest.mark.parametrize("fault", ["missing", "changed_bytes", "file_replaced", "root_replaced",
                                   "reported_only", "setup_exit_pin", "cold_pin"])
def test_resource_sample_needs_original_bytes_and_ntfs_identity_at_every_boundary(rehearsal, fault):
    gate, root, *_ = rehearsal
    probe = importlib.import_module("release_setup_live")
    case = make_case(rehearsal, "resource-sample")
    install = Path(case["installation"])
    sample = install / probe.RESOURCE_SAMPLE
    if fault == "missing":
        sample.rename(sample.with_name("unused-name.bin"))
    elif fault == "changed_bytes":
        sample.write_bytes(b"!" * len(probe.RESOURCE_SAMPLE_BYTES))
    elif fault == "file_replaced":
        sample.rename(sample.with_name("original-fixture.bin"))
        sample.write_bytes(probe.RESOURCE_SAMPLE_BYTES)
    elif fault == "root_replaced":
        resource_root = sample.parent.parent
        archived = resource_root.rename(install / "original-resource-fixture")
        resource_root.mkdir()
        (archived / sample.parent.name).rename(sample.parent)
    elif fault == "reported_only":
        for name in ("before", "cold"):
            _change(root, case, name, lambda row: row.update(resource=_stamp(SAMPLE)))
        for name in ("setup_started", "setup_exit"):
            _change(root, case, name, lambda row: row.update(before_sha256=case["artifacts"]["before"]["sha256"]))
    elif fault == "setup_exit_pin":
        _change(root, case, "setup_exit", lambda row: row["resource_sample_after"]["root"].update(created=0))
    else:
        _change(root, case, "notebook_reopen", lambda row: row["resource_sample"]["fixture"].update(created=0))
    with pytest.raises(ValueError, match="resource_sample_unproved"):
        _verify(rehearsal, case)


@pytest.mark.parametrize("fault", ["missing", "changed", "insufficient", "alias", "wrong_owner_scope", "wrong_active"])
def test_collector_rejects_missing_or_unbound_before_evidence_before_starting_setup(rehearsal, monkeypatch, fault):
    gate, root, _, target, setup, *_ = rehearsal
    collector = importlib.import_module("collect-setup-rehearsal")
    monkeypatch.setattr(collector, "ROOT", root)
    case = make_case(rehearsal, "before-binding")
    install = Path(case["installation"])
    # The previous upgrade's cold installation is the input for the next hop.
    before = root / case["artifacts"]["cold"]["path"]
    marker = install / "data/qa-setup-rehearsal/sample.bin"
    if fault == "missing":
        marker.rename(marker.with_name("missing.bin"))
    elif fault == "changed":
        marker.write_bytes(b"!" * len(SAMPLE))
    else:
        row = json.loads(before.read_bytes())
        if fault == "wrong_owner_scope":
            row["selected"]["native_data_root"] = str(root / "foreign")
        elif fault == "wrong_active":
            row["build_id"] = "f" * 64
        else:
            row["pins"].pop("qa-setup-rehearsal/revision.json")
            if fault == "alias":
                row["pins"]["qa-setup-rehearsal/SAMPLE.bin"] = _stamp(SAMPLE)
        before.write_text(json.dumps(row), encoding="utf-8")
    args = SimpleNamespace(installation=install, setup=setup["path"], setup_sha256=setup["sha256"],
                           source_manifest_sha256=target["manifest_sha256"], before=before, full_slots=True,
                           temporary=install.parent / "t-5678abcd", evidence=root / ".validation/rehearsal/start")

    def forbidden(*_, **__):
        pytest.fail("a missing or contradictory source witness reached the installer")

    monkeypatch.setattr(collector, "subprocess", SimpleNamespace(Popen=forbidden, DEVNULL=-3))
    with pytest.raises(ValueError, match="(data_unproved|cold_process_unproved|live_member_changed)"):
        collector.observe_setup(args)
    assert not args.temporary.exists() and not args.evidence.exists()


def test_setup_cannot_supply_the_old_observation_after_upgrading(rehearsal):
    _, root, *_ = rehearsal
    case = make_case(rehearsal, "late-binding")
    _change(root, case, "before", lambda row: row.update(extra="added after the run"))
    with pytest.raises(ValueError, match="setup_process_unproved"):
        _verify(rehearsal, case)


@pytest.mark.parametrize("before_missing", [True, False])
def test_wrapper_samples_before_launch_and_again_after_exit(rehearsal, monkeypatch, before_missing):
    gate, root, _, target, setup, _, _ = rehearsal
    case = make_case(rehearsal, "resource-wrapper", scenario="fresh")
    collector = importlib.import_module("collect-setup-rehearsal")
    monkeypatch.setattr(collector, "ROOT", root)
    probe = importlib.import_module("release_setup_live")
    install = Path(case["installation"])
    sample = install / probe.RESOURCE_SAMPLE
    evidence = root / ".validation/rehearsal/wrapper-output"
    temporary = install.parent / "t-12345678"
    started = []
    if before_missing:
        sample.rename(sample.with_name("original-fixture.bin"))

    class Process:
        pid = 222

        def __enter__(self):
            return self

        def __exit__(self, *_):
            pass

        def poll(self):
            return 0

        def wait(self):
            sample.rename(sample.with_name("original-fixture.bin"))
            sample.write_bytes(probe.RESOURCE_SAMPLE_BYTES)
            return 0

    def fake_popen(*_, **__):
        started.append(True)
        return Process()

    monkeypatch.setattr(collector, "subprocess", SimpleNamespace(Popen=fake_popen, DEVNULL=-3))
    args = SimpleNamespace(full_slots=False, setup=setup["path"], setup_sha256=setup["sha256"],
                           source_manifest_sha256=target["manifest_sha256"], installation=install, evidence=evidence,
                           temporary=temporary, before=root / case["artifacts"]["cold"]["path"])
    with pytest.raises(ValueError, match="resource_sample_unproved"):
        collector.observe_setup(args)
    assert started == ([] if before_missing else [True])
    if not before_missing:
        ended = json.loads((evidence / "setup-exit.json").read_bytes())
        assert ended["before_sha256"] == case["artifacts"]["cold"]["sha256"]
        assert ended["exit_code"] == 0
        begin, end = ended["resource_sample"]["file"], ended["resource_sample_after"]["file"]
        assert begin["sha256"] == end["sha256"] and begin["stamp"]["id"] != end["stamp"]["id"]


@pytest.mark.parametrize("fault", ["target_image", "source_image", "setup_image", "changed_image_pin", "wrong_scope",
                                   "other_collector", "other_notebook_collector"])
def test_bound_rehearsal_does_not_trust_process_paths_or_manifest_names(rehearsal, fault):
    gate, root, source, target, setup, *_ = rehearsal
    case = make_case(rehearsal, "image")
    install = Path(case["installation"])
    if fault == "setup_image":
        exe = setup["path"]
        exe.rename(exe.with_suffix(".old"))
        exe.write_bytes(b"inert Setup")
    elif fault == "changed_image_pin":
        _change(root, case, "notebook_write", lambda row: row["image_pin"]["stamp"].update(created=0))
    elif fault == "wrong_scope":
        _change(root, case, "setup_started", lambda row: row.update(mode="update"))
    elif fault == "other_collector":
        for name in ("setup_started", "setup_exit", "notebook_write", "notebook_reopen"):
            _change(root, case, name, lambda row: row.update(collector_sha256="0" * 64))
    elif fault == "other_notebook_collector":
        _change(root, case, "notebook_write", lambda row: row.update(collector_sha256="0" * 64))
    else:
        build = target if fault == "target_image" else source
        exe = install / ".r" / build["build_id"][:16] / "yichen.exe"
        exe.write_bytes(b"x" * len(DESKTOP))
    with pytest.raises(ValueError, match="(setup_process_unproved|live_member_changed|notebook_cold_unproved)"):
        _verify(rehearsal, case)


def test_collector_locks_non_disposable_roots_and_the_actual_setup_image(rehearsal):
    gate, root, source, _, setup, *_ = rehearsal
    collector = importlib.import_module("collect-setup-rehearsal")
    for relative in ("other/i", "ugproof-123456789abc/other", "ugproof-123456789abc/i/data", "../i"):
        with pytest.raises(ValueError):
            gate.isolated_path(root, root / ".work" / relative)
    install = root / ".work" / "ugproof-123456789abc" / "i"
    data = install / "data"
    (data / "system").mkdir(parents=True)
    (install / gate.MANIFEST).write_text(json.dumps(_program(source["version"], source["build_id"])), encoding="utf-8")
    (install / "yichen.exe").write_bytes(DESKTOP)
    live = gate.ReadOnlySetup(root, install)
    with live.pin_update_roots() as pins, live.pin_image(setup["path"], setup=True) as stamp:
        assert stamp["length"] == len(b"inert Setup")
        assert pins["data"] == gate.directory_id(live.stamp(data))
        (data / "system" / "writer").write_bytes(b"normal child write")
        for path in (setup["path"], data, install, install.parent):
            with pytest.raises(OSError):
                path.rename(path.with_name("replaced"))
        with pytest.raises(OSError):
            setup["path"].write_bytes(b"unapproved")
        collector._preflight_source(live, install, source["manifest_sha256"], False)
        with pytest.raises(ValueError):
            collector._preflight_source(live, install, source["manifest_sha256"], True)
        with pytest.raises(ValueError):
            collector._preflight_source(live, install, "f" * 64, False)
    # The selector must not redirect a valid installation to external Data.
    pointer = {"schema_version": 2, "base_build_id": "2" * 64, "active_build_id": source["build_id"],
               "previous_build_id": None, "installation_root": str(install), "session_id": "9" * 64,
               "data_root": str(root / "foreign")}
    (install / "active-release.json").write_text(json.dumps(pointer), encoding="utf-8")
    with pytest.raises(ValueError, match="selector_unproved"):
        collector._preflight_source(live, install, source["manifest_sha256"], False)
    assert not (root / "foreign").exists()


@pytest.mark.parametrize("fault", ["pending_scope", "new_session", "moved_slot", "changed_pointer", "wrong_pid", "late_snapshot"])
def test_refusal_snapshot_cannot_be_replaced_by_a_cancelled_string(rehearsal, fault):
    _, root, *_ = rehearsal
    case = make_case(rehearsal, "refusal-change")

    def change(row):
        if fault == "pending_scope":
            row["state"]["pending"] = "new pending"
        elif fault == "new_session":
            row["state"]["sessions"]["u-" + "d" * 64] = row["state"]["installation"]
        elif fault == "moved_slot":
            row["state"]["slots"].pop(next(iter(row["state"]["slots"])))
        elif fault == "changed_pointer":
            row["state"]["pointer"]["sha256"] = "d" * 64
        elif fault == "wrong_pid":
            row["pid"] += 1
        else:
            row["observed_ns"] = 12_002_000_000

    _change(root, case, "after_refusal", change)
    with pytest.raises(ValueError, match="refusal_unproved"):
        _verify(rehearsal, case)


@pytest.mark.parametrize("fault", ["old_id_as_new", "same_process", "early_note", "missing_wal_visibility",
                                   "rewritten_original", "hardlinked_main"])
def test_new_notebook_sample_needs_distinct_cold_process_and_original_sqlite(rehearsal, fault):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "notes")
    install = Path(case["installation"])
    spec = json.loads((root / case["artifacts"]["notebook_probe"]["path"]).read_bytes())
    relative, _ = gate.notebook_probe(spec)
    notebook = install / "data" / relative
    if fault == "old_id_as_new":
        _change(root, case, "notebook_probe", lambda row: row.update(added=row["original"]))
    elif fault == "same_process":
        _change(root, case, "notebook_reopen", lambda row: row.update(pid=23117))
    elif fault == "early_note":
        _change(root, case, "notebook_write", lambda row: row.update(started_ns=12_006_000_000, exited_ns=12_006_500_000))
    elif fault == "missing_wal_visibility":
        notebook.with_name(notebook.name + "-wal").write_bytes(b"synthetic undrained WAL")
    elif fault == "hardlinked_main":
        try:
            os.link(notebook, notebook.with_name("inert-alias.sqlite3"))
        except PermissionError as error:
            pytest.skip(f"Windows sandbox denied creation of the inert hardlink: winerror={error.winerror}")
    else:
        with sqlite3.connect(notebook) as db:
            db.execute("UPDATE documents SET payload='{}' WHERE id=?", (spec["original"]["document_id"],))
        db.close()
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        _verify(rehearsal, case)


@pytest.mark.parametrize("fault", ["orphan", "wrong_root", "old_format", "not_ready", "unrelated_installation", "wrong_activation"])
def test_two_valid_sqlite_samples_cannot_replace_root_forwarding_and_native_readiness(rehearsal, fault):
    _, root, *_ = rehearsal
    case = make_case(rehearsal, "root-readback")

    def corrupt(row):
        if fault == "old_format":
            row.pop("root_launch")
        elif fault == "orphan":
            row["root_launch"]["child_parent_pid"] += 1
        elif fault == "wrong_root":
            row["root_launch"]["root_image_pin"]["sha256"] = "e" * 64
        elif fault == "not_ready":
            row["root_launch"]["ready"]["phase"] = "warming"
        elif fault == "unrelated_installation":
            row["root_launch"]["ready"]["data_root"] = str(root / "other-launch" / "data")
        else:
            row["root_launch"]["activation_sha256"] = "0" * 64

    _change(root, case, "notebook_reopen", corrupt)
    with pytest.raises(ValueError, match="(root_launch|native_owner)_unproved"):
        _verify(rehearsal, case)


def test_a_preexisting_new_id_is_not_target_created(rehearsal):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "preexisting")
    install = Path(case["installation"])
    spec = json.loads((root / case["artifacts"]["notebook_probe"]["path"]).read_bytes())
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        gate.read_notebook_probe(gate.ReadOnlySetup(root, install), install / "data", spec, baseline=True)
    assert gate.discover_notebook_probe(gate.ReadOnlySetup(root, install), install / "data", spec["person"], spec["workspace"],
                                        "QA Setup old-note", "QA Setup new-note") == spec


@pytest.mark.parametrize("fault", [None, "empty_initial_r1", "whitespace_r1", "template", "canvas"])
def test_original_notebook_sample_needs_actual_plain_paged_body(rehearsal, fault):
    gate, root, *_ = rehearsal
    install = root / ".work/ugproof-123456789abc/i"
    data = install / "data"
    spec = {"schema_version": 2, "person": "d" * 64, "workspace": "f" * 32,
            "original": {"document_id": "old-note", "operation_id": "old-op"},
            "added": {"document_id": "new-note", "creation_operation_id": "new-create", "operation_id": "new-op"}}
    relative, _ = gate.notebook_probe(spec)
    original_body = {"empty_initial_r1": "", "whitespace_r1": " \t\n"}.get(fault, "Pre-upgrade sample text.")
    _create_nb(data / relative, spec, original_body=original_body)
    if fault in {"template", "canvas"}:
        with sqlite3.connect(data / relative) as db:
            raw, = db.execute("SELECT result FROM operations WHERE id='old-op'").fetchone()
            result = json.loads(raw)
            document = result["document"]
            if fault == "template":
                document["templateStamp"] = {"templateId": "synthetic-template"}
            else:
                document["kind"] = "canvas"
            db.execute("UPDATE documents SET payload=?,kind=? WHERE id='old-note'", (json.dumps(document), document["kind"]))
            db.execute("UPDATE operations SET result=?", (json.dumps(result),))
        db.close()
    live = gate.ReadOnlySetup(root, install)
    if fault is not None:
        with pytest.raises(ValueError, match="notebook_cold_unproved"):
            gate.read_notebook_probe(live, data, spec, baseline=True)
    else:
        sample = gate.read_notebook_probe(live, data, spec, baseline=True)
        assert sample["original"]["main_text_sha256"] == _stamp(original_body.encode())["sha256"]
        assert original_body not in json.dumps(sample)


@pytest.mark.parametrize("fault", ["title_only", "template", "duplicate_creation", "duplicate_final", "creation_before_write"])
def test_notebook_receipts_bind_the_actual_paged_body_and_write_window(rehearsal, fault):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "notebook-native-receipts")
    install = Path(case["installation"])
    spec = json.loads((root / case["artifacts"]["notebook_probe"]["path"]).read_bytes())
    relative, _ = gate.notebook_probe(spec)
    notebook = install / "data" / relative
    added = spec["added"]
    creation = fault in {"duplicate_creation", "creation_before_write"}
    op_id = added["creation_operation_id" if creation else "operation_id"]
    with sqlite3.connect(notebook) as db:
        fingerprint, raw_result = db.execute("SELECT fingerprint,result FROM operations WHERE id=?", (op_id,)).fetchone()
        result = json.loads(raw_result)
        if fault.startswith("duplicate"):
            result["receipt"]["operation_id"] = "other-op"
            db.execute("INSERT INTO operations VALUES(?,?,?)", ("other-op", fingerprint, json.dumps(result)))
        else:
            if fault == "creation_before_write":
                early = "1970-01-01T00:00:12.003Z"
                result["receipt"]["updated_at"] = result["document"]["updatedAt"] = early
            else:
                document = result["document"]
                if fault == "template":
                    document["templateStamp"] = {"templateId": "synthetic-template"}
                else:
                    document["content"]["main"] = [{"value": "  "}]
                db.execute("UPDATE documents SET payload=? WHERE id=?", (json.dumps(document), added["document_id"]))
            db.execute("UPDATE operations SET result=? WHERE id=?", (json.dumps(result), op_id))
    db.close()
    if fault == "creation_before_write":
        # These snapshots agree with the real SQLite bytes; only the PID window rejects them.
        actual = gate.read_notebook_probe(gate.ReadOnlySetup(root, install), install / "data", spec)
        for name in ("notebook_write", "notebook_reopen"):
            _change(root, case, name, lambda row: row.update(sample=actual))
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        _verify(rehearsal, case)


def test_removed_document_operations_are_still_preexisting_in_notebook_baseline(rehearsal):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "notebook-orphan-receipt")
    install = Path(case["installation"])
    spec = json.loads((root / case["artifacts"]["notebook_probe"]["path"]).read_bytes())
    relative, _ = gate.notebook_probe(spec)
    data = install / "data"
    with sqlite3.connect(data / relative) as db:
        added = spec["added"]
        for op_id in (added["creation_operation_id"], added["operation_id"], "new-edit"):
            db.execute("DELETE FROM operations WHERE id=?", (op_id,))
        db.execute("DELETE FROM documents WHERE id=?", (added["document_id"],))
        # Not either currently selected operation ID; this still proves prior use of the document ID.
        result = {"receipt": {"document_id": added["document_id"], "operation_id": "different-op", "revision": 1}}
        db.execute("INSERT INTO operations VALUES(?,?,?)", ("different-op", "3" * 64, json.dumps(result)))
    db.close()
    with pytest.raises(ValueError, match="notebook_cold_unproved"):
        gate.read_notebook_probe(gate.ReadOnlySetup(root, install), data, spec, baseline=True)


def test_refusal_observation_rejects_a_real_pending_file_in_isolated_ntfs(rehearsal):
    with pytest.raises(ValueError, match="live_member_changed"):
        make_case(rehearsal, "pending-while-paused", refusal_effect=True)


@pytest.mark.parametrize("fault", ["none", "advanced", "mutated", "redirected", "partial", "completed"])
def test_collector_only_releases_operator_after_a_stable_refusal(rehearsal, monkeypatch, capsys, fault):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "operator-signal")
    collect = importlib.import_module("collect-setup-rehearsal")
    install = Path(case["installation"])
    live = gate.ReadOnlySetup(root, install)
    state = gate.refusal_snapshot(live, install)
    prefix = (root / case["artifacts"]["refusal_diagnostic"]["path"]).read_bytes()
    final = (root / case["artifacts"]["setup_diagnostic"]["path"]).read_bytes()
    evidence = root / ".validation/rehearsal/signals"
    evidence.mkdir()
    started = {"pid": 222, "resource_sample": gate.read_resource_sample(live)}
    clock = [0.0]
    events = []

    def read(_):
        events.append("read")
        if fault == "redirected":
            raise ValueError("release.path_redirected")
        if len(events) == 1:
            raise FileNotFoundError
        if len(events) == 2 or fault == "partial":
            return prefix[:-3]
        if fault == "completed" or (fault == "advanced" and len(events) > 3):
            return final
        return prefix

    def tick(delta):
        clock[0] += delta
        assert clock[0] < 6, "incomplete consent should not hang collection"

    def wait():
        events.append("wait")
        return 0

    monkeypatch.setattr(collect, "_read_diagnostic", read)
    monkeypatch.setattr(collect, "time", SimpleNamespace(monotonic=lambda: clock[0], sleep=tick, time_ns=lambda: 123))
    process = SimpleNamespace(pid=222, poll=lambda: None, wait=wait)
    if fault == "mutated":
        (install / "data/system/maintenance-pending.next.json").write_bytes(b"unexpected")

    def observe():
        collect._observe_wrapper(process, started, True, live, install, evidence, evidence / "setup-diagnostic.ini", state)

    if fault == "none":
        observe()
        assert (evidence / "refusal-diagnostic.ini").read_bytes() == prefix
        assert json.loads((evidence / "after-refusal.json").read_bytes())["state"] == state
    else:
        with pytest.raises(ValueError, match="refusal_unproved"):
            observe()
        assert not (evidence / "refusal-diagnostic.ini").exists()
        assert not (evidence / "after-refusal.json").exists()
    output = capsys.readouterr().out
    assert ("may now reconfirm" in output) == (fault == "none")
    assert ("STOP:" in output) == (fault != "none")
    assert events[-1] == "wait" and (evidence / "setup-exit.json").exists()


def test_refusal_collector_reads_through_the_nsis_write_sharing_contract(rehearsal):
    gate, root, *_ = rehearsal
    case = make_case(rehearsal, "open-diagnostic")
    collect = importlib.import_module("collect-setup-rehearsal")
    api = gate.ReadOnlySetup(root, Path(case["installation"])).api
    original = root / case["artifacts"]["refusal_diagnostic"]["path"]
    path = original.with_name("live-writer.ini")
    buffer = original.read_bytes()
    api.WriteFile.argtypes = (wintypes.HANDLE, wintypes.LPCVOID, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD), wintypes.LPVOID)
    handle = api.CreateFileW(str(path), 0x40000000, 1, None, 1, 0x80, None)
    assert handle != wintypes.HANDLE(-1).value
    try:
        wrote = wintypes.DWORD()
        assert api.WriteFile(handle, buffer, len(buffer), ctypes.byref(wrote), None)
        assert wrote.value == len(buffer)
        assert gate.read_refusal_prefix(collect._read_diagnostic(path), path, 222) == 3
    finally:
        api.CloseHandle(handle)


@pytest.mark.parametrize("tamper", ["pg_data", "replaced_intent", "replaced_q1_certificate", "recreated_archive_parents",
                                     "archive_selector", "replaced_old_warning", "removed_old_torn_result"])
def test_protected_ancestry_is_read_from_same_installation_after_multiple_commits(rehearsal, monkeypatch, tamper):
    gate, root, _, _, setup, descriptor, stamp = rehearsal
    archive = importlib.import_module("prepare-signed-update")
    q1 = _identity("0.2.4", archive.PUBLIC_024_BUILD)
    v026 = _identity("0.2.6", "8" * 64)
    fixture = gate, root, q1, v026, setup, descriptor, stamp
    monkeypatch.setattr(archive, "PUBLIC_024_MANIFEST", q1["manifest_sha256"])
    monkeypatch.setattr(gate, "W23_MANIFEST", _identity("0.2.3", gate.W23_BUILD)["manifest_sha256"])
    warning = {"replaced_old_warning": "warning", "removed_old_torn_result": "torn"}.get(tamper)
    case = make_case(fixture, "carry", scenario="protected_local_024", prior_id=gate.W23_BUILD,
                     prior_manifest=gate.W23_MANIFEST, prior_warning=warning)
    install = Path(case["installation"])
    live = gate.ReadOnlySetup(root, install)
    refs = case["artifacts"]
    initial = json.loads((root / refs["journal"]["path"]).read_bytes())
    selected = initial["activation"]["candidate"]
    original = initial["activation"]["previous"]
    local = install / ".yu" / f"u-{original['session_id']}"
    archive_pin = gate._verify_protected_archive(live, local)
    origin = (_verify_case(fixture, case)[2] if warning else
              gate._record_protected_origin(live, install, original, selected, archive_pin))
    origin_path = ".validation/rehearsal/first-026"
    cases = q1_cases(case)
    original_review = _pin(record(root, f"{origin_path}/review.json", {
        "schema_version": 2, "kind": gate.KIND, "target": v026, "setup_sha256": setup["sha256"],
        "setup_descriptor_sha256": descriptor, "cases": cases}))
    readers = _pin(record(root, f"{origin_path}/readers.json", {"synthetic": True}))
    binding = {**v026, "dependency_lock_sha256": "a" * 64}
    original_plan = _pin(record(root, f"{origin_path}/approved.json", {
        "schema_version": 1, "kind": gate.LOCAL_026_KIND, "tag": "v0.2.6", "setup_from": gate.local_026_sources(),
        "candidate": "build/fixture", "setup_receipt": {}, "notices_and_sources": {}, "target": binding,
        "data_protection": {"setup_rehearsal": original_review, "after_activation": gate.AFTER_ACTIVATION,
                            "source_readers": readers}}))
    verified = {"schema_version": 1, "status": gate.LOCAL_026_VERIFIED, "tag": "v0.2.6",
                "plan_sha256": original_plan["sha256"], "target": binding, "setup_from": gate.local_026_sources(),
                "setup_descriptor_sha256": descriptor,
                "local_assets": [{"role": "setup_executable", "sha256": setup["sha256"]}],
                "data_protection": {"setup_rehearsal_sha256": original_review["sha256"], "after_activation": gate.AFTER_ACTIVATION,
                                    "setup_cases": q1_summary(q1["build_id"]), "source_readers_sha256": readers["sha256"],
                                    "reviewed_codec_build_ids": sorted(source["build_id"] for source in gate.local_026_sources()),
                                    "online_origin": {"schema_version": 1, "installation": cases[2]["installation"]},
                                    "protected_origin": origin}}
    original_report = _pin(record(root, f"{origin_path}/offline-verification.json", verified))
    v027, sid = _identity("0.2.7", "3" * 64), "4" * 64
    interim_selected = {**selected, "session_id": sid, "active_build_id": v027["build_id"], "previous_build_id": v026["build_id"]}
    interim_request = {**initial["request"], "program_root": str(install / ".r" / v026["build_id"][:16]),
                       "session_id": sid, "expected_build_id": v027["build_id"]}
    interim = {**initial, "activation": {"previous": selected, "candidate": interim_selected}, "request": interim_request,
               "program_only_validation": {**initial["program_only_validation"], "scope": gate.SAME_CONTRACT,
                                           "owner_contracts_unchanged": True},
               "previous_version": "0.2.6", "candidate_version": "0.2.7", "updated_at_ms": 13_000,
               "recovery_point": {"schema_version": 2, "previous_manifest_sha256": v026["manifest_sha256"],
                                  "candidate_manifest_sha256": v027["manifest_sha256"]}}
    interim_session = install / ".yu" / f"u-{sid}"
    interim_ref = record(root, (interim_session / gate.JOURNAL).relative_to(root).as_posix(), interim)
    record(root, (interim_session / "owner.json").relative_to(root).as_posix(), {"schema_version": 1,
            "request": interim_request, "directory": live.stamp(interim_session)})
    child = {"previous_version": "0.2.7", "request": {"session_id": "5" * 64},
             "activation": {"previous": interim_selected}, "updated_at_ms": 14_000,
             "recovery_point": {"previous_manifest_sha256": v027["manifest_sha256"]}}
    history = {"schema_version": 2, "origin": {"approved_plan": original_plan, "offline_verification": original_report},
               "sessions": [{"session_id": sid, "journal_sha256": interim_ref["sha256"]},
                            {"session_id": selected["session_id"], "journal_sha256": refs["journal"]["sha256"]}]}
    gate._verify_carried_protection(root, live, install, history, child)
    with pytest.raises(ValueError, match="protected_ancestry_unproved"):
        gate._verify_carried_protection(root, live, install, {**history, "sessions": history["sessions"][1:]}, child)
    invalid_report = _pin(record(root, f"{origin_path}/unpaired-report.json", {**verified, "plan_sha256": "0" * 64}))
    with pytest.raises(ValueError, match="protected_ancestry_unproved"):
        gate._verify_carried_protection(root, live, install, {
            **history, "origin": {**history["origin"], "offline_verification": invalid_report}}, child)
    legacy_protection = dict(verified["data_protection"])
    legacy_protection["protected_origin"] = {**legacy_protection["protected_origin"], "schema_version": 1}
    legacy_report = _pin(record(root, f"{origin_path}/legacy-report.json", {**verified, "data_protection": legacy_protection}))
    with pytest.raises(ValueError, match="protected_ancestry_unproved"):
        gate._read_protected_origin(root, install, {**history["origin"], "offline_verification": legacy_report})
    wrong_installation = make_case(fixture, "other-origin", scenario="protected_local_024",
                                   prior_id=gate.W23_BUILD, prior_manifest=gate.W23_MANIFEST)
    with pytest.raises(ValueError, match="protected_ancestry_unproved"):
        gate._read_protected_origin(root, Path(wrong_installation["installation"]), history["origin"])
    if tamper == "pg_data":
        pg = local / "old-data/postgres/cluster/PG_VERSION"
        pg.write_bytes(b"99\n")
        expected_error = "live_member_changed"
    elif tamper == "recreated_archive_parents":
        old_program = local / "old-program"
        archived_parents = old_program.rename(local / "original-layout-fixture")
        slot = old_program / ".r" / gate.W23_BUILD[:16]
        slot.parent.mkdir(parents=True)
        (archived_parents / ".r" / slot.name).rename(slot)
        moved = gate._verify_protected_archive(live, local)
        assert moved["slot"] == archive_pin["slot"] and moved["old_program"] != archive_pin["old_program"]
        expected_error = "protected_ancestry_unproved"
    elif tamper == "archive_selector":
        (local / "old-program" / "active-release.json").write_bytes(b"{}")
        expected_error = "live_protected_archive_layout_unproved"
    elif tamper == "removed_old_torn_result":
        (local / "retention-result.next.json").rename(local / "original-torn-result.json")
        expected_error = "protected_ancestry_unproved"
    else:
        path = {"replaced_intent": install / ".yu" / f"u-{selected['session_id']}" / "retention-intent.json",
                "replaced_old_warning": local / "retention-result.json",
                "replaced_q1_certificate": local / "owned-old-data.json"}[tamper]
        same_bytes = path.read_bytes()
        path.rename(path.with_name("original-fixture.json"))
        path.write_bytes(same_bytes)
        expected_error = "protected_ancestry_unproved"
    with pytest.raises(ValueError, match=expected_error):
        gate._verify_carried_protection(root, live, install, history, child)


def test_future_full_slot_from_arbitrary_ancestry_is_not_accepted(rehearsal):
    gate, root, source, target, setup, descriptor, stamp = rehearsal
    fixture = gate, root, source, _identity("0.2.7", target["build_id"]), setup, descriptor, stamp
    case = make_case(fixture, "not-carried")
    with pytest.raises(ValueError, match="protected_ancestry_unproved"):
        _verify(fixture, case)


def test_rolling_credit_belongs_to_online_build_not_same_version_setup_alternative(rehearsal, monkeypatch):
    gate, root, _, target, setup, descriptor, stamp = rehearsal
    a = _identity("0.2.6", "a" * 64)
    b = _identity("0.2.6", "b" * 64)
    target = _identity("0.2.7", target["build_id"])
    delivery = gate.DeliveredSource(a, gate.Q1_PUBLIC, "3" * 64, ("1" * 64, "2" * 64), [], [])
    observed = []

    def inspect_case(_root, _path, case, src, _target, _setup, _descriptor, _collector, carried):
        if carried is not None:
            observed.append((src, carried))
        return case["installation"], case["installation"], None

    monkeypatch.setattr(gate, "_case", inspect_case)

    def check(source):
        fresh = [{"scenario": "fresh", "source_build_id": row["build_id"], "artifacts": {},
                  "installation": row["build_id"]} for row in (a, b)]
        full = {"scenario": "full_slots", "source_build_id": source["build_id"],
                "installation": "continued", "artifacts": {"protected_history": {}}}
        ref = _pin(record(root, ".validation/rehearsal/next.json", {"schema_version": 2, "kind": gate.KIND,
            "target": target, "setup_sha256": setup["sha256"], "setup_descriptor_sha256": descriptor,
            "cases": [*fresh, full]}))
        return gate.verify(root, ref, [({}, a), ({}, b)], target, setup, descriptor, delivery=delivery)

    with pytest.raises(ValueError, match="protected_ancestry_unproved"):
        check(b)
    assert observed == []
    assert len(check(a)["setup_cases"]) == 3 and observed == [(a, delivery)]
