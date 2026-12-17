"""A synthetic handoff tests binding and refusals, not actual installation or GitHub."""
from copy import deepcopy
import importlib.util
import json
from pathlib import Path
import struct
from types import SimpleNamespace

import pytest


TOOL = Path(__file__).resolve().parents[2] / "tools/release/finish-private-021-setup.py"
SPEC = importlib.util.spec_from_file_location("finish_private_021_setup", TOOL)
finish = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(finish)
p = finish.publisher
OLD = finish.predecessor.BUILD
NEW = "a" * 64
INSTALL = finish.win_path(r"I:\review .validation\.validation\u21-test\installed")
STATE = INSTALL.parent / "yc-111111111111"
NOW = 1795132800000


def write(path, item):
    raw = item if isinstance(item, bytes) else json.dumps(item).encode("ascii")
    path.write_bytes(raw)
    return finish.smoke.hash_bytes(raw)


@pytest.fixture
def review(tmp_path, monkeypatch):
    setup, evidence, remote, upgrade = (tmp_path / name for name in ("setup", "publisher", "github", "upgrade"))
    for folder in (setup, evidence, remote, upgrade):
        folder.mkdir()
    machine = {name: {"name": name, "size_bytes": 17, "sha256": f"{i:064x}"}
               for i, name in enumerate(sorted(p.MACHINE_CONTROLS | p.DELTA_CONTROLS | {"delta-001.bin"}), 1)}
    source = {"version": "0.2.0", "build_id": OLD,
              "program_files": [{"path": "yichen.exe", "sha256": "b" * 64},
                                {"path": finish.predecessor.HELPER, "sha256": "c" * 64}]}
    target = {"version": "0.2.1", "build_id": NEW, "program_files": [{"path": "yichen.exe", "sha256": "d" * 64}]}
    monkeypatch.setattr(finish.predecessor, "MANIFEST_SHA", write(upgrade / "source-manifest.json", source))
    plan = {"kind": "application", "tag": finish.TAG, "build_id": NEW, "source_build_ids": [OLD],
            "source_commit": "e" * 40, "title": "Fixture", "notes": "Not an actual release",
            "manifest_sha256": write(upgrade / "target-manifest.json", target), "dependency_lock_sha256": "f" * 64,
            "human_bundle": {"sha256": "a" * 64}}
    setup_name = finish.smoke.OUTER
    payload = setup / setup_name
    setup_asset = {"name": setup_name, "path": payload, "size_bytes": 5, "sha256": write(payload, b"setup")}
    assets = {**machine, setup_name: setup_asset}
    args = SimpleNamespace(plan=tmp_path / "plan.json", plan_sha256="7" * 64,
                           package_smoke_receipt=tmp_path / "smoke.json", package_smoke_sha256="8" * 64,
                           publisher_evidence=evidence, github_snapshot=remote, upgrade_witness=upgrade / "witness.json")
    calls = []
    monkeypatch.setattr(p, "release_plan", lambda path, digest: (plan, assets))
    monkeypatch.setattr(finish, "reviewed_path", lambda path: path)
    monkeypatch.setattr(finish.smoke, "verify_receipt", lambda path, digest, **binding: calls.append((path, digest, binding)))

    def external_api_forbidden(*args, **kwargs):
        pytest.fail("read-only handoff must not access GitHub or credentials")

    monkeypatch.setattr(p, "existing_publisher_token", external_api_forbidden)
    monkeypatch.setattr(p, "GitHub", external_api_forbidden)
    bindings = {name: {"name": name, "id": i, "size": row["size_bytes"], "digest": "sha256:" + row["sha256"],
                       "state": "uploaded", "url": f"{p.REPOSITORY_API}/releases/assets/{i}"}
                for i, (name, row) in enumerate(machine.items(), 101)}
    receipt = {"schema_version": 1, "repository_id": p.REPOSITORY_ID, "release_id": 42, "assets": bindings,
               "delivery_stage": "machine_only_before_original_020_upgrade", "status": "published_private_verified",
               "tag": finish.TAG, "source_commit": plan["source_commit"], "kind": plan["kind"],
               "plan_sha256": args.plan_sha256, "package_smoke_sha256": args.package_smoke_sha256}
    published = {"id": 42, "tag_name": finish.TAG, "draft": False, "prerelease": False,
                 "url": f"{p.REPOSITORY_API}/releases/42", "published_at": "2026-11-20T00:00:00Z", "assets": list(bindings.values())}
    latest = {**published, "name": plan["title"], "body": plan["notes"], "immutable": False}
    repo = {"id": p.REPOSITORY_ID, "full_name": p.REPOSITORY, "private": True, "url": p.REPOSITORY_API}
    commit = {"sha": plan["source_commit"]}
    args.published_receipt_sha256 = write(evidence / "published-receipt.json", receipt)
    write(evidence / "published-release.json", published)
    for name, obj in (("repository", repo), ("latest", latest), ("tag-commit", commit)):
        write(remote / f"{name}.json", obj)

    session = "1" * 64
    request = {"program_root": str(INSTALL), "installation_root": str(INSTALL), "data_root": str(INSTALL / "data"),
               "backup_root": str(INSTALL / ".yu"), "candidate_root": str(STATE / "update" / f"u-{session[:12]}" / "program"),
               "session_id": session, "expected_build_id": NEW}
    previous = {"schema_version": 2, "installation_root": str(INSTALL), "data_root": request["data_root"],
                "base_build_id": OLD, "active_build_id": None, "previous_build_id": None, "session_id": session}
    active = {**previous, "active_build_id": NEW}
    note = {"version": "0.2.1", "supported_sources": [OLD], **{key: plan[key] for key in ("build_id", "manifest_sha256", "dependency_lock_sha256")}}
    prepared = {"schema_version": 1, "task_id": session, "notice": note, "request": request, "candidate_root": request["candidate_root"]}
    journal = {"schema_version": 3, "phase": "activated_without_data_migration", "previous_version": "0.2.0", "candidate_version": "0.2.1",
               "request": request, "error_code": None, "activation": {"previous": previous, "candidate": active}, "updated_at_ms": NOW + 30,
               "program_only_validation": {"scope": "whole_release_program_only_no_data_migration", "data_snapshot_unchanged": True,
                                           "owner_contracts_unchanged": True, "authenticated_owner_readback_performed": False},
               "inventory_sha256": write(upgrade / "backup-inventory.json", {"schema_version": 2})}
    for name, obj in (("prepared", prepared), ("maintenance-journal", journal), ("active-release", active)):
        write(upgrade / f"{name}.json", obj)
    for i, name in enumerate(finish.CHECKPOINTS):
        png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR" + struct.pack(">II", 640 + i, 480) + bytes(24) + b"\0\0\0\0IEND\xaeB`\x82"
        write(upgrade / f"{name}.png", png)

    def process(pid, image, digest, start, seen):
        return {"pid": pid, "image": str(image), "sha256": digest * 64, "started_ms": NOW + start, "observed_ms": NOW + seen}

    new_exe = INSTALL / ".r" / NEW[:16] / "yichen.exe"
    processes = {"old": process(11, INSTALL / "yichen.exe", "b", 1, 10),
                 "helper": process(12, STATE / f"desktop-helper-{'c' * 64}" / "yichen-updater.exe", "c", 11, 20),
                 "first": process(13, new_exe, "d", 31, 40), "cold": process(14, new_exe, "d", 51, 60)}
    offer = finish.smoke.hash_bytes(bytes.fromhex(machine["update.json"]["sha256"]) + bytes.fromhex(machine["update-delta.json"]["sha256"]))
    processes["helper"].update(parent_pid=11, arguments=["update-online-desktop", str(INSTALL), "0.2.1", NEW, offer, "upgrade"])
    marker = "U21-123456789abc"
    witness = {"schema_version": 1, "kind": finish.UPGRADE_KIND, "scope": "disposable_install_synthetic_owner", "operator": "TestOwner",
               "owner_marker": marker, "repository_id": p.REPOSITORY_ID, "release_id": 42, "published_receipt_sha256": args.published_receipt_sha256,
               "source_build_id": OLD, "target_build_id": NEW, "target_manifest_sha256": plan["manifest_sha256"],
               "machine_asset_ids": {name: row["id"] for name, row in bindings.items()}, "processes": processes,
               "cold_idle": {"scope_app_pids": [], "observed_ms": NOW + 50},
               "checkpoints": {name: {"pid": pid, "observed_ms": NOW + offset, "note": "Manually witnessed " + marker}
                               for name, pid, offset in zip(finish.CHECKPOINTS, [11, 12, 13, 14, 14], [9, 19, 39, 57, 59])}}

    def seal_witness():
        witness["artifact_sha256"] = {name: finish.smoke.hash_bytes((upgrade / name).read_bytes()) for name in finish.ARTIFACTS}
        args.upgrade_witness_sha256 = write(args.upgrade_witness, witness)

    seal_witness()
    return SimpleNamespace(args=args, calls=calls, plan=plan, assets=assets, evidence=evidence, latest=latest,
                           witness=witness, journal=journal, publisher=receipt, payload=payload, seal=seal_witness, upgrade=upgrade)


def test_handoff_binds_same_smoke_exact_machine_ids_and_real_setup_bytes_without_upload(review):
    result = finish.handoff(review.args)
    assert result["upload_authorized"] is False and result["release_id"] == 42
    assert result["machine_assets_to_preserve"] == review.publisher["assets"]
    assert [row["path"] for row in result["only_setup_assets_for_review"]] == [review.payload]
    assert review.calls == [(review.args.package_smoke_receipt, review.args.package_smoke_sha256,
                              {"build_id": NEW, "manifest_sha256": review.plan["manifest_sha256"],
                               "installer_bundle_receipt_sha256": review.plan["human_bundle"]["sha256"]})]


def test_missing_upgrade_refuses_before_plan_or_smoke(review, monkeypatch):
    review.args.upgrade_witness = review.upgrade / "missing" / "witness.json"
    monkeypatch.setattr(p, "release_plan", lambda *_: pytest.fail("missing original upgrade should refuse immediately"))
    with pytest.raises(ValueError, match="actual original 0.2.0 upgrade witness is missing"):
        finish.handoff(review.args)


@pytest.mark.parametrize(("change", "reason"), [
    ("receipt_smoke", "not bound to this plan and smoke"), ("asset_id", "asset IDs"), ("immutable", "immutable"),
    ("changed_setup", "asset digest differs"), ("status_only", "original 0.2.0 human witness"),
    ("rollback", "clean program-only commit"), ("offer_id", "no original online helper"),
    ("warm_process", "no separate cold relaunch"), ("unpreserved_owner", "unbound human checkpoint: cold-owner"),
    ("duplicate_screenshot", "reused upgrade screenshots"),
])
def test_handoff_refuses_substitution_or_incomplete_evidence(review, change, reason):
    a, w = review.args, review.witness
    if change == "receipt_smoke":
        altered = dict(review.publisher, package_smoke_sha256="b" * 64)
        a.published_receipt_sha256 = write(review.evidence / "published-receipt.json", altered)
    elif change == "asset_id":
        latest = deepcopy(review.latest)
        latest["assets"][0].update(id=998, url=f"{p.REPOSITORY_API}/releases/assets/998")
        write(a.github_snapshot / "latest.json", latest)
    elif change == "immutable":
        write(a.github_snapshot / "latest.json", dict(review.latest, immutable=True))
    elif change == "changed_setup":
        review.payload.write_bytes(b"other")
    elif change == "status_only":
        a.upgrade_witness_sha256 = write(a.upgrade_witness, {"status": "passed", "data_preserved": True})
    elif change == "rollback":
        write(review.upgrade / "maintenance-journal.json", dict(review.journal, phase="rolled_back"))
        review.seal()
    elif change == "offer_id":
        w["processes"]["helper"]["arguments"][4] = "e" * 64
        review.seal()
    elif change == "warm_process":
        w["processes"]["cold"]["pid"] = w["processes"]["first"]["pid"]
        review.seal()
    elif change == "unpreserved_owner":
        w["checkpoints"]["cold-owner"]["note"] = "Looked good with some unrelated data"
        review.seal()
    elif change == "duplicate_screenshot":
        write(review.upgrade / "cold-owner.png", (review.upgrade / "old-owner.png").read_bytes())
        review.seal()
    with pytest.raises(ValueError, match=reason):
        finish.handoff(a)
