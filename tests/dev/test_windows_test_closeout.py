import hashlib
import json
import os
from pathlib import Path
import subprocess

import pytest

from tools.dev import windows_test_closeout as closeout


ROUND = ".validation/example"
LEDGER = f"{ROUND}/windows-test-closeout.json"
EVIDENCE = f"{ROUND}/close-observation.json"
MIRROR = "build/example"
PROGRAM = f"{MIRROR}/build/p"
MEDIA = f"{MIRROR}/build/setup"
SETUP = f"{MEDIA}/YiChen-0.2.6-Setup.exe"
PACKAGING = SETUP + ".packaging-evidence"
ARCHIVE_PROOF = f"{MEDIA}/installer-program-verification.json"
MANIFEST = f"{PROGRAM}/{closeout.MANIFEST}"
DS = ".validation/ds-0123456789ab"
DS_STAGE = ".validation/ds-stage-0123456789ab"
SMOKE = f"runtime_state/desktop-launch-smoke-{'2' * 32}/sealed-program-install.json"
FRESH = ".validation/example-fresh/installed-baseline"
FRESH_RECEIPT = ".validation/example-fresh/receipt.json"
INSTALLER_HASH = hashlib.sha256(b"fixture").hexdigest()
SLOT = ".work/example-upgrade"
BACKUP = f"{SLOT}/i/.yu"
RUN_ID = "e" * 32
RUN = f".tmp/managed-runs/{RUN_ID}"
BUILD_ID = "b" * 64


def put(root, path, payload):
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(payload if isinstance(payload, bytes) else json.dumps(payload).encode())


def artifact(kind, path, state, reason, **fields):
    return dict(kind=kind, path=path, state=state, reason=reason, evidence=EVIDENCE, **fields)


def volume_row(name, data=b"media"):
    return {"name": name, "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def upgrade_fixture(registration, slot=SLOT):
    root, spec = registration
    spec["not_in_recipe"].pop("upgrade")
    spec["artifacts"].extend([
        artifact("upgrade_slot", slot, "retained", "protected_data"),
        artifact("upgrade_backup", f"{slot}/i/.yu", "retained", "recovery_point"),
    ])
    put(root, f"{slot}/i/.yu/data-copy", b"private fixture backup")


def online_fixture(registration):
    root, spec = registration
    spec["not_in_recipe"].pop("online")
    base = f"{ROUND}/media"
    target = {**spec["candidate"], "version": "0.2.7"}
    index = {"schema_version": 1, "kind": "yichen_file_delta_v1", "target": target,
             "assets": [volume_row("delta-001.bin", b"part")]}
    note = {**target, "schema_version": 1, "program": {"parts": [volume_row("program.zip")]}}
    for name, payload in {
        "online/update.json": note, "online/update.json.minisig": b"fixture", "online/program.zip": b"media",
        "delta/update-delta.json": index, "delta/update-delta.json.minisig": b"fixture",
        "delta/delta-manifest.json": (root / MANIFEST).read_bytes(), "delta/delta-001.bin": b"part",
    }.items():
        path = f"{base}/{name}"
        put(root, path, payload)
        kind = "online_delta" if name.endswith(".bin") else "online_control"
        spec["artifacts"].append(artifact(kind, path, "retained", "media"))
    return f"{base}/delta/update-delta.json", f"{base}/delta/delta-001.bin", index


@pytest.fixture
def registration(tmp_path, request):
    root = tmp_path / "workspace"
    version = getattr(request, "param", "0.2.6")
    setup, packaging = (p.replace("0.2.6", version) for p in (SETUP, PACKAGING))
    put(root, EVIDENCE, {"observation": "synthetic closeout only"})
    put(root, MANIFEST, {"build_id": BUILD_ID, "version": version, "platform": "windows-x86_64",
                         "program_files": [{"path": "runtime/powershell/pwsh.zip"}]})
    manifest = (root / MANIFEST).read_bytes()
    identity = {"build_id": BUILD_ID, "version": version, "manifest_sha256": hashlib.sha256(manifest).hexdigest()}
    descriptor = {**identity, "schema_version": 1, "kind": "installer_whole_program_archive",
                  "program": {"parts": [volume_row(f"program.zip.{i:03}") for i in (1, 2)]}}
    archive_sha = hashlib.sha256(json.dumps(descriptor).encode()).hexdigest()
    for path in (DS, FRESH):
        put(root, f"{path}/{closeout.MANIFEST}", manifest)
    put(root, f"{DS_STAGE}/{closeout.DESCRIPTOR}", descriptor)
    native = {**identity, "schema_version": 1, "status": "installed", "data_created": False,
              "overwrote_existing": False, "application_started": False, "target_root": str(root / DS)}
    put(root, SMOKE, {"schema_version": 1, "source_root": str(root / PROGRAM), "target_root": str(root / DS),
                      "archive_root": str(root / MEDIA), "archive_descriptor_sha256": archive_sha,
                      "archive_staging_root": str(root / DS_STAGE), "install_fresh_stdout": json.dumps(native)})
    put(root, FRESH_RECEIPT, {
        "schema_version": 1, "startup_protocol": 2, "installer_sha256": INSTALLER_HASH, "temporary_root": None,
        **identity, "kind": "internal_release_fresh_acceptance", "status": "passed",
        "program_archive_descriptor_sha256": archive_sha, "installer": str(root / setup),
        "candidate": str(root / PROGRAM), "installed_program": str(root / FRESH),
    })
    put(root, f"{MEDIA}/{closeout.DESCRIPTOR}", descriptor)
    put(root, ARCHIVE_PROOF, {"schema_version": 1, "descriptor_sha256": archive_sha,
                              "kind": "whole_program_archive_matches_seal"})
    for i in (1, 2):
        put(root, f"{MEDIA}/program.zip.{i:03}", b"media")
    put(root, setup, b"fixture")
    put(root, setup + ".json", {**identity, "status": "compiled_not_runtime_accepted",
                                "schema_version": 2, "startup_protocol": 2, "sha256": INSTALLER_HASH,
                                "kind": "fresh_or_managed_program_update_test_installer",
                                "packaging_evidence_root": str(root / packaging), "length": 7,
                                "program_archive": {**identity, "descriptor_sha256": archive_sha,
                                                    "archive_root": str(root / MEDIA)},
                                "source_root": str(root / PROGRAM), "output": str(root / setup)})
    put(root, f"{packaging}/packaging-result.json", {
        "schema_version": 1, "build_id": BUILD_ID, "status": "compiled_not_runtime_accepted",
        "output": str(root / setup), "compiled_receipt": str(root / (setup + ".json")),
    })
    put(root, f"{packaging}/{closeout.DESCRIPTOR}", descriptor)
    for name in ("events.jsonl", "packaging-provenance.json", "packaging-provenance.initial.json"):
        put(root, f"{packaging}/{name}", {"example": True})
    put(root, f"{MIRROR}/target/output", b"cache")
    put(root, f"{MIRROR}/node_modules/output", b"dependency")
    put(root, f"{RUN}/scratch/output", b"scratch")
    logs = {name: f"{RUN}/evidence/{name.title()}.log" for name in closeout.PHASE_ORDER[:8]}
    for log in logs.values():
        put(root, log, b"synthetic; never parsed")
    put(root, f"{RUN}/result.json", {"schema": 1, "run": RUN_ID, "exit": 0, "job_closed": True})
    spec = {
        "schema_version": 1, "kind": "windows_test_closeout", "round_id": "example", "owner": "windows-release",
        "candidate": {"manifest": MANIFEST, "build_id": BUILD_ID, "manifest_sha256": identity["manifest_sha256"]},
        "not_in_recipe": {"upgrade": EVIDENCE, "online": EVIDENCE},
        "artifacts": [
            artifact("mirror_dependency", f"{MIRROR}/node_modules", "closed", "reproducible"),
            artifact("mirror_target", f"{MIRROR}/target", "closed", "reproducible"),
            artifact("program", PROGRAM, "retained", "exact_input"),
            artifact("full_volume", f"{MEDIA}/program.zip.001", "retained", "media"),
            artifact("full_volume", f"{MEDIA}/program.zip.002", "retained", "media"),
            artifact("package_control", f"{MEDIA}/{closeout.DESCRIPTOR}", "retained", "evidence"),
            artifact("package_control", setup + ".json", "retained", "evidence"),
            artifact("package_control", ARCHIVE_PROOF, "retained", "evidence"),
            artifact("package_evidence", packaging, "retained", "evidence"),
            artifact("installer", setup, "retained", "media"),
            artifact("verify_evidence", SMOKE, "retained", "evidence"),
            artifact("verify_install", DS, "closed", "temporary"),
            artifact("verify_stage", DS_STAGE, "closed", "temporary"),
            artifact("fresh_install", FRESH, "retained", "evidence"),
            artifact("fresh_evidence", FRESH_RECEIPT, "retained", "evidence"),
        ],
        "managed_runs": [{"id": RUN_ID, "phase": "build", "evidence": logs.pop("build"), "covers": logs}],
    }
    return root, spec


def report(registration, **options):
    root, spec = registration
    put(root, LEDGER, spec)
    return closeout.report_closeout(root, LEDGER, **options)


def item(spec, kind):
    return next(row for row in spec["artifacts"] if row["kind"] == kind)


def test_registered_round_is_read_only(registration, monkeypatch, capsys):
    root, spec = registration
    put(root, LEDGER, spec)
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    monkeypatch.setattr(closeout.wa, "measure", lambda _: pytest.fail("default must be shallow"))
    before = {p: p.read_bytes() for p in root.rglob("*") if p.is_file()}
    assert closeout.main(["--registration", str(root / LEDGER)]) == 0
    result = json.loads(capsys.readouterr().out)
    assert result["status"] == "registration_accounted_for", result["issues"]
    assert result["cleanup_authorized"] is result["live_processes_checked"] is False
    assert {row["kind"] for row in result["artifacts"]} >= {
        kind for kind, phase in closeout.PHASE.items() if phase not in spec["not_in_recipe"]
    } | {"managed_scratch", "managed_evidence"}
    assert result["release_accepted"] is result["rehearsal_acceptance_checked"] is False
    assert result["issues"] == []
    assert {p: p.read_bytes() for p in root.rglob("*") if p.is_file()} == before
    with pytest.raises(SystemExit) as error:
        closeout.main(["--registration", LEDGER, "--apply"])
    assert error.value.code == 2


def test_preserved_reference_and_mixed_upgrade_are_not_measured(registration, monkeypatch):
    root, spec = registration
    consumer = "tools/dev/next-recipe.ps1"
    put(root, consumer, b"synthetic")
    item(spec, "mirror_dependency").update(state="referenced", reason="next_recipe", consumer=consumer)
    upgrade_fixture(registration)
    put(root, f"{SLOT}/i/data/do-not-touch.db", b"private fixture")
    measured = []

    def measure(path, *, skip_names):
        assert {"data", "old-data", "identity", ".git"} <= skip_names
        measured.append(path.relative_to(root).as_posix())
        return 1, 0

    monkeypatch.setattr(closeout.wa, "measure", measure)
    result = report(registration, sizes=True)
    assert result["status"] == "registration_accounted_for", result["issues"]
    assert set(measured) == {f"{MIRROR}/node_modules", f"{MIRROR}/target", PROGRAM, DS_STAGE, f"{RUN}/scratch"}
    assert not any(row.get("logical_bytes") is not None for row in result["artifacts"] if row["path"] in {SLOT, BACKUP, DS, FRESH})


def test_draft_is_stdout_only_never_grants_closure(registration, monkeypatch, capsys):
    root, _ = registration
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    put(root, f"{MIRROR}/var/build/pyinstaller/intermediate.pkg", b"pkg")
    put(root, f"{MIRROR}/build/lib/lib.py", b"lib")
    put(root, f"{MIRROR}/.validation/native/receipt.json", b"gate")
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "windows-release",
                          "--verify-id", "0123456789ab", "--fresh-root", ".validation/example-fresh",
                          "--upgrade-slot", SLOT, "--run", f"build={RUN_ID}",
                          "--run", f"gate={RUN_ID}", "--run", f"online={RUN_ID}"]) == 0
    draft = json.loads(capsys.readouterr().out)
    paths = {r["path"] for r in draft["artifacts"]}
    assert {DS, DS_STAGE, FRESH, SLOT, BACKUP, SETUP, f"{MIRROR}/build/lib", f"{MIRROR}/var/build",
            f"{MIRROR}/.validation/native", f"{MEDIA}/program.zip.002"} <= paths
    assert not (root / LEDGER).exists()
    assert all(r["state"] == "open" for r in draft["artifacts"])
    assert all(r["evidence"] is None for r in draft["artifacts"])
    assert draft["managed_runs"] == [{
        "id": RUN_ID, "phase": "build", "evidence": f"{RUN}/evidence/Build.log",
        "covers": {"gate": f"{RUN}/evidence/Gate.log", "online": None},
    }]
    assert report((root, draft))["status"] == "hold"


def test_manifest_projection_and_verify_receipt_can_be_inside_the_frozen_mirror(registration, monkeypatch, capsys):
    root, spec = registration
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    put(root, f"{MIRROR}/{DS}/{closeout.MANIFEST}", (root / MANIFEST).read_bytes())
    put(root, f"{MIRROR}/{DS_STAGE}/{closeout.DESCRIPTOR}", (root / MEDIA / closeout.DESCRIPTOR).read_bytes())
    assert report(registration)["status"] == "hold"
    smoke = json.loads((root / SMOKE).read_bytes())
    native = json.loads(smoke["install_fresh_stdout"])
    native["target_root"] = str(root / MIRROR / DS)
    smoke.update(target_root=native["target_root"], archive_staging_root=str(root / MIRROR / DS_STAGE),
                 install_fresh_stdout=json.dumps(native))
    put(root, f"{MIRROR}/{SMOKE}", smoke)
    for kind, name in (("verify_install", DS), ("verify_stage", DS_STAGE), ("verify_evidence", SMOKE)):
        spec["artifacts"].append(artifact(kind, f"{MIRROR}/{name}", "retained", "evidence"))
    assert report(registration)["status"] == "registration_accounted_for"
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "example",
                          "--verify-receipt", SMOKE, "--verify-receipt", f"{MIRROR}/{SMOKE}"]) == 0
    rows = json.loads(capsys.readouterr().out)["artifacts"]
    assert {r["path"] for r in rows if r["kind"] == "verify_install"} == {DS, f"{MIRROR}/{DS}"}
    native.update(application_started=True)
    put(root, f"{MIRROR}/{SMOKE}", {**smoke, "install_fresh_stdout": json.dumps(native)})
    assert report(registration)["status"] == "hold"


@pytest.mark.parametrize("fresh_root", [f"{ROUND}/fresh", f"{ROUND}/fresh/case-01", f"{MIRROR}/{ROUND}/fresh"])
def test_fresh_uses_the_executing_scripts_validation_and_build_roots(registration, fresh_root, monkeypatch, capsys):
    root, spec = registration
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    receipt, install = f"{fresh_root}/receipt.json", f"{fresh_root}/installed-baseline"
    fresh = json.loads((root / FRESH_RECEIPT).read_bytes())
    put(root, receipt, {**fresh, "installed_program": str(root / install)})
    put(root, f"{install}/{closeout.MANIFEST}", (root / MANIFEST).read_bytes())
    item(spec, "fresh_install")["path"] = install
    item(spec, "fresh_evidence")["path"] = receipt
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "packaging",
                          "--fresh-root", fresh_root]) == 0
    paths = {row["path"] for row in json.loads(capsys.readouterr().out)["artifacts"]}
    assert {receipt, install} <= paths
    result = report(registration)
    assert result["status"] == "registration_accounted_for", result["issues"]


def test_fresh_external_route_is_never_visited_or_echoed(registration, tmp_path, monkeypatch, capsys):
    root, spec = registration
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    fresh = json.loads((root / FRESH_RECEIPT).read_bytes())
    local = ".work/fresh-example"
    name = f"{local}/installed-release"
    put(root, f"{name}/{closeout.MANIFEST}", (root / MANIFEST).read_bytes())
    item(spec, "fresh_install")["path"] = name
    put(root, FRESH_RECEIPT, {**fresh, "temporary_root": str(root / local), "installed_program": str(root / name)})
    assert report(registration)["status"] == "hold"
    item(spec, "fresh_install")["path"] = FRESH
    foreign = tmp_path / "foreign-sensitive-name"
    put(root, FRESH_RECEIPT, {**fresh, "temporary_root": str(foreign), "installed_program": str(foreign / "installed-release")})
    original = Path.lstat

    def require_local(path, *args, **kwargs):
        assert not path.is_relative_to(foreign)
        return original(path, *args, **kwargs)

    monkeypatch.setattr(Path, "lstat", require_local)
    result = report(registration)
    assert result["status"] == "hold" and "foreign-sensitive-name" not in json.dumps(result)
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "test",
                          "--fresh-root", ".validation/example-fresh"]) == 0
    rows = json.loads(capsys.readouterr().out)["artifacts"]
    assert not any(r["kind"] == "fresh_install" for r in rows)


def test_alternate_archive_of_same_candidate_cannot_supply_verify_stage(registration):
    root, spec = registration
    directory = f"{ROUND}/media/alternate"
    descriptor = json.loads((root / MEDIA / closeout.DESCRIPTOR).read_bytes())
    descriptor["program"]["parts"] = [volume_row("program.zip")]
    archive = f"{directory}/{closeout.DESCRIPTOR}"
    proof = f"{directory}/installer-program-verification.json"
    put(root, archive, descriptor)
    put(root, proof, {"schema_version": 1, "kind": "whole_program_archive_matches_seal",
                      "descriptor_sha256": hashlib.sha256((root / archive).read_bytes()).hexdigest()})
    put(root, f"{directory}/program.zip", b"media")
    spec["artifacts"].extend([artifact("package_control", archive, "retained", "evidence"),
                               artifact("package_control", proof, "retained", "evidence"),
                               artifact("full_volume", f"{directory}/program.zip", "retained", "media")])
    assert report(registration)["status"] == "registration_accounted_for"
    put(root, f"{DS_STAGE}/{closeout.DESCRIPTOR}", descriptor)
    result = report(registration)
    assert result["status"] == "hold"
    assert any("verify copy differs" in e["issue"] for e in result["issues"])


def test_partial_measurement_stops_at_private_subtree(registration, monkeypatch):
    root, spec = registration
    private = root / RUN / "scratch/data"
    put(root, f"{RUN}/scratch/data/do-not-open", b"x" * 8192)
    scan = os.scandir

    def denied(path):
        assert not Path(path).is_relative_to(private)
        return scan(path)

    monkeypatch.setattr(os, "scandir", denied)
    result = report(registration, sizes=True)
    assert result["status"] == "hold"
    scratch, = [r for r in result["artifacts"] if r["kind"] == "managed_scratch"]
    assert scratch["unmeasured_entries"] == 1 and scratch["logical_bytes"] == 7
    assert scratch["state"] == "unproved"


@pytest.mark.parametrize("misbound", ["borrowed_proof", "missing_job_file", "unrelated_log", "late_evidence",
                                      "fake_coverage", "no_omission", "contradiction", "missing_proof",
                                      "failed_packaging", "missing_provenance", "bad_projection", "proof_schema"])
def test_cannot_close_on_unrelated_evidence(registration, misbound):
    root, spec = registration
    managed = spec["managed_runs"][0]
    if misbound == "borrowed_proof":
        managed["evidence"] = EVIDENCE
    elif misbound == "missing_job_file":
        (root / managed["covers"]["archive"]).unlink()
    elif misbound == "unrelated_log":
        managed["covers"]["archive"] = managed["evidence"]
    elif misbound == "late_evidence":
        os.utime(root / RUN / "result.json", (1_500_000_000, 1_500_000_000))
    elif misbound == "fake_coverage":
        managed["covers"] = list(managed["covers"])
    elif misbound == "no_omission":
        spec["not_in_recipe"].pop("upgrade")
    elif misbound == "contradiction":
        upgrade_fixture(registration)
        spec["not_in_recipe"]["upgrade"] = EVIDENCE
    elif misbound == "missing_proof":
        (root / ARCHIVE_PROOF).unlink()
        spec["artifacts"] = [r for r in spec["artifacts"] if r["path"] != ARCHIVE_PROOF]
    elif misbound == "failed_packaging":
        put(root, f"{PACKAGING}/packaging-failure.json", {"status": "failed_or_unknown"})
    elif misbound == "missing_provenance":
        (root / PACKAGING / "packaging-provenance.initial.json").unlink()
    elif misbound == "bad_projection":
        smoke = json.loads((root / SMOKE).read_bytes())
        put(root, SMOKE, {**smoke, "archive_staging_root": str(root / ".validation/ds-stage-999999999999")})
    else:
        put(root, SMOKE, {"install_fresh_stdout": "{bad json"})
    assert report(registration)["status"] == "hold"


def test_registered_setup_lane_requires_distinct_index_temp_and_backup_without_reading_data(registration, monkeypatch, capsys):
    root, spec = registration
    slot = ".work/ugproof-123456789abc"
    temporary = f"{slot}/t-efabcd01"
    upgrade_fixture(registration, slot)
    put(root, f"{temporary}/some-private-file", b"private")
    review = f"{ROUND}/review.json"
    notice = f"{ROUND}/YiChen-0.2.6-Notices-and-Sources.zip"
    source = {**spec["candidate"], "version": "0.2.6"}
    refs = {}
    for k in ("setup_started", "setup_exit", "result", "journal"):
        name = f"{ROUND}/q1/{k}.json"
        put(root, name, b"synthetic")
        refs[k] = {"path": name if k == "result" else str(root / name), "sha256": "1" * 64}
    put(root, review, {"schema_version": 2, "kind": "public_windows_setup_rehearsal", "target": source,
                       "setup_sha256": INSTALLER_HASH, "setup_descriptor_sha256": hashlib.sha256(
                           (root / MEDIA / closeout.DESCRIPTOR).read_bytes()).hexdigest(),
                       "cases": [{"installation": f"{slot}/i", "source_build_id": "7" * 64,
                                  "scenario": "upgraded", "artifacts": refs}]})
    put(root, notice, b"placeholder")
    spec["artifacts"].extend([artifact("notices", notice, "retained", "media"),
                               artifact("setup_review", review, "retained", "evidence")])
    assert report(registration)["status"] == "hold"
    spec["artifacts"].append(artifact("upgrade_temporary", temporary, "retained", "recovery_point", usage="prior_only"))
    assert report(registration)["status"] == "hold"
    item(spec, "upgrade_temporary")["usage"] = "this_round"
    result = report(registration)
    assert result["status"] == "registration_accounted_for", result["issues"]
    assert not result["rehearsal_acceptance_checked"] and "some-private-file" not in json.dumps(result)
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "example",
                          "--setup-review", review, "--notices", notice]) == 0
    rows = json.loads(capsys.readouterr().out)["artifacts"]
    assert {slot, temporary, f"{slot}/i/.yu", notice} <= {r["path"] for r in rows}
    assert next(r["usage"] for r in rows if r["path"] == temporary) is None
    (root / ROUND / "q1/result.json").unlink()
    assert report(registration)["status"] == "hold"


@pytest.mark.parametrize("registration", ["0.2.7"], indirect=True)
def test_rolling_online_round_keeps_old_temp_and_controls_separate(registration, monkeypatch, capsys):
    root, spec = registration
    online_fixture(registration)
    slot = ".work/ugproof-abcdef012345"
    upgrade_fixture(registration, slot)
    prior, current = f"{slot}/t-00000001", f"{slot}/t-00000002"
    control = f"{slot}/yc-0123456789ab"
    tasks = f"{control}/update"
    for folder in (prior, current, tasks):
        put(root, f"{folder}/private.txt", b"private")
    review = f"{ROUND}/online-rehearsal.json"
    notice = f"{ROUND}/YiChen-0.2.7-Notices-and-Sources.zip"
    put(root, notice, b"notices")
    put(root, review, {"schema_version": 1, "kind": "public_windows_online_rehearsal",
                       "target": {**spec["candidate"], "version": "0.2.7"}, "installation": str(root / slot / "i")})
    spec["artifacts"].extend([
        artifact("online_review", review, "retained", "evidence"),
        artifact("notices", notice, "retained", "media"),
        artifact("upgrade_temporary", current, "retained", "protected_data", usage="this_round"),
    ])
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    original = Path.iterdir

    def forbid_private_walk(path):
        assert path not in {root / p for p in (control, tasks, prior, current, BACKUP, f"{slot}/i")}
        return original(path)

    monkeypatch.setattr(Path, "iterdir", forbid_private_walk)
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "rehearsal",
                          "--online-review", review]) == 0
    draft = json.loads(capsys.readouterr().out)
    assert {prior, current, control, tasks} <= {r["path"] for r in draft["artifacts"]}
    first = report(registration)
    assert first["status"] == "hold"
    assert {prior, control, tasks} <= {r["path"] for r in first["artifacts"] if r["state"] == "unassigned"}
    spec["artifacts"].extend([
        artifact("upgrade_temporary", prior, "retained", "protected_data", usage="prior_only"),
        artifact("upgrade_control", control, "retained", "protected_data"),
        artifact("upgrade_tasks", tasks, "retained", "protected_data"),
    ])
    result = report(registration, sizes=True)
    assert result["status"] == "registration_accounted_for", result["issues"]
    assert item(result, "upgrade_tasks")["usage"] == "shared_installation"
    assert "private.txt" not in json.dumps(result)
    item(spec, "upgrade_tasks").update(state="closed", reason="temporary")
    assert report(registration)["status"] == "hold"


@pytest.mark.parametrize("split", [False, True])
def test_optional_delivery_zip_is_not_confused_with_setup_volumes(registration, monkeypatch, capsys, split):
    root, spec = registration
    directory = f"{ROUND}/media/bundle"
    name = "YiChen-0.2.6-Windows-x64-Setup.zip"
    volumes = [volume_row(f"{name}.{i:03}") for i in (1, 2)] if split else [volume_row(name)]
    for row in volumes:
        path = f"{directory}/{row['name']}"
        put(root, path, b"media")
        spec["artifacts"].append(artifact("bundle_volume", path, "retained", "media"))
    assert report(registration)["status"] == "hold"
    receipt = f"{ROUND}/bundle-integrity.json"
    proof = {
        "schema_version": 1, "status": "package_integrity_checked_not_installation_accepted",
        "build_id": BUILD_ID, "version": "0.2.6",
        "descriptor_sha256": hashlib.sha256((root / MEDIA / closeout.DESCRIPTOR).read_bytes()).hexdigest(),
        "members": [Path(SETUP).name, "payload/program.zip.001", "payload/program.zip.002", "INSTALL.txt", "repair.bat"],
        "volumes": volumes,
    }
    put(root, receipt, proof)
    spec["artifacts"].append(artifact("bundle_evidence", receipt, "retained", "evidence"))
    result = report(registration)
    assert result["status"] == "registration_accounted_for", result["issues"]
    monkeypatch.setattr(closeout.wa, "ROOT", root)
    assert closeout.main(["--registration", LEDGER, "--draft-from", MANIFEST, "--owner", "example"]) == 0
    draft = json.loads(capsys.readouterr().out)
    assert {r["path"] for r in draft["artifacts"] if r["kind"].startswith("bundle_")} == {
        receipt, *(f"{directory}/{row['name']}" for row in volumes)
    }
    if split:
        put(root, f"{directory}/{volumes[1]['name']}", b"wrong volume length")
    else:
        put(root, receipt, {**proof, "members": proof["members"][:-1]})
    assert report(registration)["status"] == "hold"


def test_residual_zip_is_visible_in_an_otherwise_retired_projection(registration):
    root, spec = registration
    vendor = f"{FRESH}/runtime/powershell/pwsh.zip"
    put(root, vendor, b"retained")
    put(root, f"{DS_STAGE}/assembled-program.zip", b"assembled")
    items = {row["path"]: row for row in report(registration)["artifacts"]}
    assert items[FRESH]["transport_archives_present"] == [{"path": vendor, "logical_bytes": 8}]
    assert items[DS_STAGE]["transport_archives_present"][0]["logical_bytes"] == 9
    assert (root / vendor).exists()
    item(spec, "fresh_install").update(state="retired", reason="reviewed_retirement")
    assert report(registration)["status"] == "hold"


@pytest.mark.parametrize("problem,expected", [
    ("unassigned", "has no declaration"),
    ("unassigned_job_output", "has no declaration"),
    ("no_stage", "pair not registered"),
    ("missing_volume", "missing path or evidence"),
    ("fake_retired", "declared absent but still present"),
    ("fake_skip", "has no declaration"),
    ("missing_evidence", "missing path or evidence"),
    ("job_open", "unbound or unclosed managed job"),
    ("job_wrong_id", "unbound or unclosed managed job"),
    ("job_failed", "job closed with a nonzero exit"),
    ("no_jobs", "no managed runs registered"),
    ("unowned_phase", "missing managed phase"),
    ("leftover_mirror_work", "has no declaration"),
    ("changed_stage", "verify copy differs"),
    ("changed_installer", "Setup compile receipt binds"),
    ("wrong_local_path", "0.2.6 is local Setup only"),
    ("forged_backup_retirement", "mixed upgrade roots"),
    ("wrong_fresh", "Fresh receipt does not prove"),
    ("wrong_setup", "Setup compile receipt binds a different"),
    ("wrong_descriptor", "archive descriptor binds a different candidate"),
    ("wrong_backup", "backup is not tied"),
    ("escape", "workspace-relative path"),
])
def test_incomplete_or_wrong_bindings_hold(registration, problem, expected):
    root, spec = registration
    if problem == "unassigned":
        put(root, f"{MEDIA}/leftover.zip", b"unexpected candidate sibling")
    elif problem == "unassigned_job_output":
        put(root, f"{RUN}/outside-scratch.bin", b"unexpected job sibling")
    elif problem == "no_stage":
        spec["artifacts"].remove(item(spec, "verify_stage"))
    elif problem == "missing_volume":
        (root / item(spec, "full_volume")["path"]).unlink()
    elif problem == "fake_retired":
        item(spec, "full_volume").update(state="retired", reason="reviewed_retirement")
    elif problem == "fake_skip":
        put(root, f"{ROUND}/media/delta/delta-001.bin", b"this was in fact produced")
    elif problem == "missing_evidence":
        item(spec, "program")["evidence"] = f"{ROUND}/missing.json"
    elif problem.startswith("job_"):
        put(root, f"{RUN}/result.json", {"schema": 1, "run": "f" * 32 if problem == "job_wrong_id" else RUN_ID,
                                        "exit": 1 if problem == "job_failed" else 0, "job_closed": problem != "job_open"})
    elif problem == "no_jobs":
        spec["managed_runs"].clear()
    elif problem == "unowned_phase":
        del spec["managed_runs"][0]["covers"]["verify"]
    elif problem == "leftover_mirror_work":
        put(root, f"{MIRROR}/var/build/sidecar/work.pkg", b"leftover")
    elif problem == "changed_stage":
        staging = f"{DS_STAGE}/{closeout.DESCRIPTOR}"
        payload = json.loads((root / staging).read_bytes())
        payload["program"]["parts"][0]["size_bytes"] = 12
        put(root, staging, payload)
    elif problem == "changed_installer":
        put(root, SETUP, b"short")
    elif problem == "wrong_local_path":
        online_fixture(registration)
    elif problem == "forged_backup_retirement":
        upgrade_fixture(registration)
        item(spec, "upgrade_backup").update(state="retired", reason="reviewed_retirement")
    elif problem == "wrong_fresh":
        old = json.loads((root / FRESH_RECEIPT).read_bytes())
        put(root, FRESH_RECEIPT, {**old, "installer_sha256": "9" * 64})
    elif problem == "wrong_setup":
        receipt = json.loads((root / (SETUP + ".json")).read_bytes())
        put(root, SETUP + ".json", {**receipt, "source_root": str(root / "build/other/build/p")})
    elif problem == "wrong_descriptor":
        put(root, f"{MEDIA}/{closeout.DESCRIPTOR}", {"schema_version": 1, "kind": "installer_whole_program_archive"})
    elif problem == "wrong_backup":
        upgrade_fixture(registration)
        item(spec, "upgrade_backup")["path"] = ".work/other-upgrade/i/.yu"
    else:
        item(spec, "program")["path"] = f"{PROGRAM}/../../../../other-project"
    result = report(registration)
    assert result["status"] == "hold"
    assert any(expected in issue["issue"] for issue in result["issues"]), result["issues"]
    if problem == "job_failed":
        scratch = item(result, "managed_scratch")
        assert scratch["state"] == "open" and scratch["reason"] == "failed"
        assert item(result, "managed_evidence")["state"] == "retained"


def test_retired_volume_and_scratch_need_explicit_absence_and_receipts(registration):
    root, spec = registration
    retirement = f"{ROUND}/retirement-receipt.jsonl"
    put(root, retirement, b"synthetic retirement observation")
    volume = item(spec, "full_volume")
    volume.update(state="retired", reason="reviewed_retirement", evidence=retirement)
    spec["managed_runs"][0]["retirement_evidence"] = retirement
    (root / volume["path"]).unlink()
    (root / f"{RUN}/scratch/output").unlink()
    (root / f"{RUN}/scratch").rmdir()
    result = report(registration)
    assert result["status"] == "registration_accounted_for", result["issues"]
    assert {row["path"] for row in result["artifacts"] if row["state"] == "retired"} == {volume["path"], f"{RUN}/scratch"}
    (root / retirement).unlink()
    assert closeout.report_closeout(root, LEDGER)["status"] == "hold"


def test_wrong_candidate_stops_before_inventory(registration):
    _, spec = registration
    spec["candidate"]["build_id"] = "c" * 64
    with pytest.raises(ValueError, match="wrong sealed candidate"):
        report(registration)


@pytest.mark.parametrize("wrong_target", [False, True])
@pytest.mark.parametrize("registration", ["0.2.7"], indirect=True)
def test_delta_volume_set_and_sizes_are_bound_to_index(registration, wrong_target):
    root, spec = registration
    control, volume, index = online_fixture(registration)
    result = report(registration)
    assert result["status"] == "registration_accounted_for", result["issues"]
    if wrong_target:
        index["target"]["build_id"] = "c" * 64
        put(root, control, index)
    else:
        put(root, volume, b"truncated")
    result = closeout.report_closeout(root, LEDGER)
    assert result["status"] == "hold"
    expected = "binds a different candidate" if wrong_target else "wrong length"
    assert any(expected in entry["issue"] for entry in result["issues"])


@pytest.mark.parametrize("part", ["delta/update-delta.json.minisig", "online/update.json.minisig",
                                 "delta/delta-manifest.json", "online/update.json", "online/program.zip"])
@pytest.mark.parametrize("registration", ["0.2.7"], indirect=True)
def test_inventory_detects_missing_siblings_even_if_registration_hides_them(registration, part):
    root, spec = registration
    online_fixture(registration)
    missing = f"{ROUND}/media/{part}"
    (root / missing).unlink()
    spec["artifacts"] = [row for row in spec["artifacts"] if row["path"] != missing]
    assert report(registration)["status"] == "hold"


def test_reparse_like_entry_always_stops_before_reading_its_children(registration, monkeypatch):
    root, spec = registration
    actual = closeout.wa.linked
    identity = closeout.wa.identity((root / DS_STAGE).lstat())[:2]
    monkeypatch.setattr(closeout.wa, "linked", lambda s: closeout.wa.identity(s)[:2] == identity or actual(s))
    result = report(registration)
    assert result["status"] == "hold"
    assert any(entry.get("path") == DS_STAGE and "linked" in entry["issue"] for entry in result["issues"])


def test_linked_artifact_is_not_read(registration, tmp_path):
    root, _ = registration
    outside = tmp_path / "outside"
    outside.mkdir()
    victim = root / DS_STAGE
    (victim / closeout.DESCRIPTOR).unlink()
    victim.rmdir()
    if os.name == "nt":
        # Test a real Windows reparse point without requiring the symlink privilege.
        subprocess.run(["cmd.exe", "/d", "/c", "mklink", "/J", str(victim), str(outside)],
                       check=True, capture_output=True)
    else:
        victim.symlink_to(outside, target_is_directory=True)
    result = report(registration)
    assert result["status"] == "hold"
    assert any(entry.get("path") == DS_STAGE and "linked" in entry["issue"] for entry in result["issues"])
