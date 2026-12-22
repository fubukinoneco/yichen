"""Synthetic bytes only; no GitHub, credentials, packaging or signing."""
from __future__ import annotations

import hashlib
import importlib
import json
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from tests.release.fixtures.local_setup_026 import q1_cases, q1_summary
from tests.release.test_private_github_release import MockGitHub, asset, make_file_delta_plan, record, tool


@pytest.fixture
def public_release(tool, monkeypatch):
    return _windows_release(tool, monkeypatch)


def _pinned(root, name, data):
    item = record(root, ".validation/prior/" + name, data)
    return {k: item[k] for k in ("path", "sha256")}


def _delivery(root, public, target, latest):
    gate = public.release_rolling_upgrade
    publisher = public.publisher
    committed = _pinned(root, "prior-journal.json", {"synthetic": True})
    installation = r"I:\isolated\synthetic"
    case = {"installation": installation, "artifacts": {"journal": committed}}
    trial = {"schema_version": 2, "kind": gate.KIND, "target": target, "cases": [case],
             "setup_descriptor_sha256": "f" * 64, "setup_sha256": "5" * 64}
    if target["version"] == "0.2.6":
        case.update(scenario="protected_local_024", source_build_id=public.archive.PUBLIC_024_BUILD)
        trial["cases"] = q1_cases(case)
        rehearsal = _pinned(root, "review.json", trial)
        readers = _pinned(root, "source-readers.json", {"synthetic": True})
        common = {"schema_version": 1, "tag": "v0.2.6", "setup_from": gate.local_026_sources(),
                  "target": dict(target, dependency_lock_sha256="a" * 64)}
        approved = _pinned(root, "approved.json", {
            **common, "kind": gate.LOCAL_026_KIND, "candidate": "build/old", "notices_and_sources": {}, "setup_receipt": {},
            "data_protection": {"setup_rehearsal": rehearsal, "after_activation": gate.AFTER_ACTIVATION,
                                "source_readers": readers}})
        verified = _pinned(root, "verified.json", {
            **common, "status": gate.LOCAL_026_VERIFIED, "plan_sha256": approved["sha256"],
            "local_assets": [{"role": "setup_executable", "sha256": trial["setup_sha256"]}],
            "setup_descriptor_sha256": trial["setup_descriptor_sha256"],
            "data_protection": {"after_activation": gate.AFTER_ACTIVATION, "setup_rehearsal_sha256": rehearsal["sha256"],
                                "setup_cases": q1_summary(case["source_build_id"]),
                                "source_readers_sha256": readers["sha256"],
                                "reviewed_codec_build_ids": sorted(row["build_id"] for row in common["setup_from"]),
                                "online_origin": {"schema_version": 1, "installation": r"I:\isolated\upgraded"},
                                "protected_origin": {"schema_version": 2, "installation": installation,
                                                     "records": {"committed_journal": committed}}}})
        return {"approved_plan": approved, "offline_verification": verified}
    history = {"schema_version": 2, "origin": {"approved_plan": {"sha256": "6" * 64},
                                              "offline_verification": {"sha256": "7" * 64}},
               "sessions": [{"session_id": "3" * 64, "journal_sha256": "4" * 64}]}
    case.update(scenario="full_slots", source_build_id="5" * 64)
    case["artifacts"]["protected_history"] = _pinned(root, "history.json", history)
    rehearsal = _pinned(root, "review.json", trial)
    assets, bindings = [], {}
    for i, name in enumerate(sorted(publisher.MACHINE_CONTROLS | publisher.DELTA_CONTROLS | {"delta-001.bin"}), 1):
        sha = target["manifest_sha256"] if name == "delta-manifest.json" else "4" * 64
        assets.append({"name": name, "path": "dist/prior/" + name, "size_bytes": 1, "sha256": sha})
        bindings[name] = {"id": i, "name": name, "size": 1, "state": "uploaded", "digest": "sha256:" + sha,
                          "url": f"{publisher.REPOSITORY_API}/releases/assets/{i}"}
    common = {"repository_id": publisher.REPOSITORY_ID, "kind": "application",
              "tag": latest["tag"], "source_commit": latest["source_commit"]}
    approved = _pinned(root, "public.json", {
        **common, "schema_version": 4, "repository": publisher.REPOSITORY, "build_id": target["build_id"],
        "manifest_sha256": target["manifest_sha256"], "expected_latest_public": gate.Q1_PUBLIC, "assets": assets,
        "source_build_ids": [case["source_build_id"]], "data_protection": {"setup_rehearsal": rehearsal}})
    published = _pinned(root, "published-receipt.json", {
        **common, "schema_version": 1, "release_id": latest["release_id"], "plan_sha256": approved["sha256"],
        "published_release_sha256": "a" * 64,
        "status": "published_public_verified", "assets": bindings, "public_predecessor": gate.Q1_PUBLIC, "machine_history": []})
    return {"approved_plan": approved, "published_receipt": published,
            "online_rehearsal": _pinned(root, "online-rehearsal.json", {"inert_target": target})}


def _windows_release(tool, monkeypatch, *, local=False, after_local=False):
    public = importlib.import_module("verify-public-github-release")
    import release_provenance as provenance
    from release_provenance import digest
    from release_source_inputs import ROLLING_INPUTS, digest_file
    from verify_internal_maintenance import MODEL_LOCK, verify_receipt
    from tests.release.fixtures.maintenance_gate_v2 import write_inert_receipt
    monkeypatch.setattr(public, "publisher", tool)
    # This fixture substitutes physical installations. The online collector
    # and the shared live gate run on NTFS in test_release_online_upgrade.py.
    def synthetic_online(root, approval, delivery, plan, published, origin, pin):
        _, proof = public.release_upgrade_sources.bound_json(root, pin)
        if proof != {"inert_target": delivery.identity}:
            raise ValueError("release.rolling_upgrade_online_rehearsal_unproved")
    monkeypatch.setattr(importlib.import_module("release_online_upgrade"), "verify_online", synthetic_online)
    for method in ("GitHub", "existing_publisher_token"):
        monkeypatch.setattr(tool, method, lambda *_a: pytest.fail("Offline verification cannot access GitHub or credentials"))
    root = tool.ROOT
    monkeypatch.setattr(public.release_data_guard, "ROOT", root)
    build_inputs = {MODEL_LOCK, *ROLLING_INPUTS}
    if local:
        build_inputs.update(provenance.PACKAGING_PATHS)
    for path in build_inputs:
        asset(root, path, b"test input: " + path.encode())
    version, target, source, setup_only = "0.3.1", "c" * 64, "b" * 64, "a" * 64
    frozen = {"schema_version": 1, "scope": "first_party_build_sources_and_locks", "source_revision": "fixture",
              "files": [{"path": path, "size_bytes": (root / path).stat().st_size, "sha256": digest_file(root / path)}
                        for path in sorted(build_inputs)]}
    frozen["inputs_sha256"] = digest(frozen)
    gate_root = root / "build/target" if local else root
    gate = write_inert_receipt(gate_root, frozen)
    plan = make_file_delta_plan(tool, monkeypatch, version, target, [source], [source, setup_only], additional_files={
        "release-source-inputs.json": json.dumps(frozen).encode(),
        "runtime/maintenance/builtin-model-assets.json": b"synthetic model inventory"})
    if local:
        # The ordinary fixture supplies inert metadata and the C++/model
        # placeholders. No online controls are part of the local media.
        version, source, setup_only = "0.2.6", public.archive.PUBLIC_024_BUILD, public.archive.PUBLIC_025_BUILD

    def path(name):
        return root / next(row["path"] for row in plan["assets"] if row["name"] == name)

    def replace(name, value):
        new = record(root, path(name), value) | {"path": path(name).relative_to(root).as_posix()}
        plan["assets"] = [new if row["name"] == name else row for row in plan["assets"]]
        return new

    manifest = json.loads(path("delta-manifest.json").read_bytes())
    if local:
        manifest.update(version=version)
        manifest["activation"]["validated_from_build_ids"] = [source, setup_only]
    manifest.update(distribution="portable-release", platform="windows-x86_64", release_channel="internal", release_role="update")
    manifest.update(data_directory="data", executable="yichen.exe", model_assets="embedded", source_revision="fixture",
                    maintenance={"schema_version": 3, "helper": public.release_data_guard.HELPER,
                                 "persistent_owner_catalog": {"roots": ["DATA"], "owners": ["fixture"]},
                                 "owner_schema_matrix": {"fixture": 1}, "sidecar_schema_matrix": {"fixture": 1}})
    manifest["activation"].update(maintenance_policy="program_only_no_migration", selection="whole_release")
    if local:
        manifest["maintenance"]["persistent_owner_catalog"]["source_bindings"] = [{"source_id": "s0142", "value": 2}]
        manifest["maintenance"]["sidecar_schema_matrix"]["families"] = [
            {"owner": "yichen.notebook", "engine": "sqlite", "schema_name": "notebook", "target_version": 2}]
        manifest["program_files"].append({"path": "docs/rehearsal.txt", "size_bytes": 1, "sha256": "3" * 64})
    old_size = path("delta-manifest.json").stat().st_size
    sealed = replace("delta-manifest.json", manifest)
    index = json.loads(path("update-delta.json").read_bytes())
    index["target"].update(manifest_sha256=sealed["sha256"], manifest_size_bytes=sealed["size_bytes"])
    replace("update-delta.json", index)
    predecessor = {**manifest, "version": "0.2.4" if local else "0.2.6" if after_local else "0.3.0", "build_id": source}
    original = record(root, "build/original/yichen-release-manifest.json", predecessor)
    other = record(root, "build/setup-only-source/yichen-release-manifest.json",
                   {**predecessor, "version": "0.2.5" if local else predecessor["version"], "build_id": setup_only})
    if local:
        from tests.release.fixtures.local_setup_026 import stage_pair
        monkeypatch.setattr(public.archive, "PUBLIC_024_MANIFEST", original["sha256"])
        monkeypatch.setattr(public.archive, "PUBLIC_025_MANIFEST", other["sha256"])
        old = []
        for ref in (original, other):
            raw = (root / ref["path"]).read_bytes()
            old.append((json.loads(raw), raw))
        manifest["maintenance"]["persistent_owner_catalog"]["source_bindings"][0]["value"] = 3
        manifest["maintenance"]["sidecar_schema_matrix"]["families"][0]["target_version"] = 3
        reviews = stage_pair(root, monkeypatch, old, manifest)
        sealed = replace("delta-manifest.json", manifest)
    helper = public.release_data_guard.HELPER
    for ref in (original, other):
        asset(root, str((root / ref["path"]).parent / helper), (root / "candidate" / helper).read_bytes())
    target_path = (gate_root / "build/p" if local else root / "build/target") / public.archive.MANIFEST
    asset(root, str(target_path), path("delta-manifest.json").read_bytes())
    if local:
        asset(root, str(target_path.parent / helper), (root / "candidate" / helper).read_bytes())
    latest = dict(public.release_rolling_upgrade.Q1_PUBLIC) if after_local else {
        "tag": "v0.3.0", "release_id": 13, "source_commit": "2" * 40}
    plan.update(schema_version=4, manifest_sha256=sealed["sha256"], source_manifest_sha256=original["sha256"],
                expected_latest_public=latest)
    readers_tool = public.release_upgrade_sources
    delivery = {} if local else {"predecessor": _delivery(root, public, readers_tool.identity(predecessor, original["sha256"]), latest)}
    index = record(root, ".validation/source-index.json", {"schema_version": 1 if local else 2, **delivery, "sources": [
        {"build_id": build, "path": ref["path"], "sha256": ref["sha256"],
         **({"codec_review": reviews[build]} if local else {})}
        for build, ref in ((source, original), (setup_only, other))]})
    calls = []

    def old_reader(evidence, label, argv, allowed):
        old_root = Path(argv[2])
        manifest_ref = next(ref for ref in (original, other) if (root / ref["path"]).parent == old_root)
        reader = target_path.parent if local else old_root
        command = "check-local-setup-edge" if local else "check-forward-edge"
        assert argv == [str(reader / helper), command, str(old_root), str(target_path.parent)] and allowed == {0}
        calls.append(old_root)
        old = json.loads((root / manifest_ref["path"]).read_bytes())
        record(evidence, f"{label}.stdout.log", {"schema_version": 1,
            "status": "local_setup_target_reader_only" if local else "metadata_compatible_only",
            **({"target_updater_sha256": hashlib.sha256((reader / helper).read_bytes()).hexdigest()} if local else {}),
            "source_version": old["version"], "source_build_id": old["build_id"], "source_manifest_sha256": manifest_ref["sha256"],
            "source_updater_sha256": next(r["sha256"] for r in old["program_files"] if r["path"] == helper),
            "target_version": version, "target_build_id": target, "target_manifest_sha256": sealed["sha256"]})
        started = {"pid": 123 + len(calls), "started_at_utc": "2026-12-19T01:00:00+00:00"}
        ended = {**started, "name": label, "exited_at_utc": "2026-12-19T01:00:02+00:00", "natural_exit_code": 0}
        record(evidence, f"{label}.started.json", started)
        record(evidence, f"{label}.exit.json", ended)
        return ended

    monkeypatch.setattr(readers_tool, "_ntfs_required", lambda _root: None)
    monkeypatch.setattr(readers_tool, "run_step", old_reader)
    evidence = root / ".validation/source-readers"
    readers_tool.execute(target_path.parent, sealed["sha256"], {k: index[k] for k in ("path", "sha256")}, evidence, root=root)
    assert calls == [(root / ref["path"]).parent for ref in (original, other)]
    receipt = evidence / "receipt.json"
    readers = {"path": receipt.relative_to(root).as_posix(), "sha256": hashlib.sha256(receipt.read_bytes()).hexdigest()}
    plan["data_protection"] = {"gate_receipt": gate.relative_to(root).as_posix(),
                               "source_readers": readers, "setup_rehearsal": {"path": ".validation/setup/review.json", "sha256": "e" * 64}}

    online_volumes = [asset(root, f"dist/not-public/program.zip.{n:03}", raw)
                      for n, raw in enumerate((b"framework one", b"framework two"), 1)]
    online = json.loads(path("update.json").read_bytes())
    online.update(version=version, manifest_sha256=sealed["sha256"], source_manifest_sha256=original["sha256"], notice="Synthetic notice",
                  known_risks=[], preserve_policy="all_user_data_and_external_dependencies", user_data_changes=[],
                  official_provider_ids=public.archive.OFFICIAL_IDS)
    online["program"].update(format="7zip_split_zip", parts=[{k: v for k, v in row.items() if k != "path"} for row in online_volumes],
                             size_bytes=sum(row["size_bytes"] for row in online_volumes),
                             sha256=hashlib.sha256(b"framework oneframework two").hexdigest())
    online["program"]["expanded_size_bytes"] += sealed["size_bytes"] - old_size
    if local:
        online["program"]["expanded_size_bytes"] = sealed["size_bytes"] + sum(
            row["size_bytes"] for row in manifest["program_files"])
    replace("update.json", online)

    setup_dir = gate_root / "build/setup"
    folder = setup_dir.relative_to(root).as_posix()
    setup_name = f"YiChen-{version}-Setup.exe" if local else f"YiChen-{version}-Internal-Test-Setup.exe"
    setup = asset(root, f"{folder}/{setup_name}", b"inert Setup exe")
    setup_volumes = [asset(root, f"{folder}/program.zip.{n:03}", raw)
                     for n, raw in enumerate((b"complete one!", b"complete two!"), 1)]
    models = [{"path": "models/standalone-only.bin", "size_bytes": 731, "sha256": "f" * 64}]
    monkeypatch.setattr(tool, "published_model_rows", lambda *_a: models)
    # This fixture has a detached placeholder, not the production LLVM reviewer.
    monkeypatch.setattr(public.archive, "uses_llvm_openmp", lambda _manifest: False)
    binding = {key: online[key] for key in ("version", "build_id", "manifest_sha256", "dependency_lock_sha256")}
    combined = hashlib.sha256(b"complete one!complete two!").hexdigest()
    program = {**online["program"], "sha256": combined,
               "parts": [{k: v for k, v in row.items() if k != "path"} for row in setup_volumes],
               "expanded_size_bytes": online["program"]["expanded_size_bytes"] + models[0]["size_bytes"]}
    descriptor = record(root, setup_dir / public.archive.INSTALLER_DESCRIPTOR,
                        {"schema_version": 1, "kind": public.archive.INSTALLER_KIND, **binding, "program": program})
    proof = record(root, setup_dir / public.archive.ARCHIVE_VERIFICATION, {
        "schema_version": 1, "kind": "whole_program_archive_matches_seal", "descriptor_sha256": descriptor["sha256"],
    })
    compiled = {"schema_version": 2, "status": "compiled_not_runtime_accepted", "package_profile": "internal",
                "version": version, "build_id": target, "startup_protocol": 2, "verified_program_archive_v1": True,
                "human_install_payload_directory": "payload", "repair_same_build_v1": True,
                "installer_pending_setup_recovery_v1": True,
                "output": str(root / setup["path"]), "length": setup["size_bytes"], "sha256": setup["sha256"],
                "program_archive": {"schema_version": 2, "status": "sealed_catalog_layout_admitted", **binding,
                                    "archive_root": str(setup_dir), "descriptor_sha256": descriptor["sha256"], "program": program},
                "maintenance_gate": {**verify_receipt(gate, frozen, root=gate_root), "candidate_build_id": target,
                                     "candidate_manifest_sha256": sealed["sha256"]}}
    if local:
        for name in ("release-source-inputs.json", public.release_data_guard.TRUST):
            asset(root, str(target_path.parent / name), (root / "candidate" / name).read_bytes())
        # Use the producer's actual descriptor and record format, without a
        # compiler or access to the caller's source tree.
        evidence = setup_dir / (setup_name + ".packaging-evidence")
        evidence.mkdir()
        with monkeypatch.context() as scoped:
            scoped.setattr(provenance._source, "snapshot", lambda folder: frozen)
            scoped.setattr(provenance, "compiler_inventory", lambda *_args: {"inert": True})
            recipe = provenance.validate_packaging(target_path.parent, gate_root / "test-compiler.exe",
                                                   root / setup["path"], evidence_root=evidence, root=gate_root)
        compiled.update(source_root=str(target_path.parent), release_role="update", fresh_only=False,
                        update_existing_managed_installation=True, update_existing_flat_default_installation=True,
                        update_scope="whole_release_program_only", packaging_evidence_root=str(evidence), packaging_recipe=recipe)
    setup_receipt = record(root, setup["path"] + ".json", compiled)
    plan["setup_receipt"] = {k: setup_receipt[k] for k in ("path", "sha256")}
    notice = asset(root, f"dist/YiChen-{version}-Notices-and-Sources.zip", b"inert reviewed sources packet")
    plan["notices_and_sources"] = notice

    # Only route the integration call here. Raw installed-application evidence
    # and the real Setup admission contract have their own synthetic unit tests.
    def setup_rehearsal(ws, ref, sources, sealed_target, installer, descriptor_sha, *, delivery=None):
        assert ws == root and ref == plan["data_protection"]["setup_rehearsal"]
        assert [entry["build_id"] for _, entry in sources] == ([source] if local else [source, setup_only])
        assert sealed_target == {name: binding[name] for name in ("version", "build_id", "manifest_sha256")}
        assert installer["sha256"] == setup["sha256"] and descriptor_sha == descriptor["sha256"]
        assert delivery is None if local else delivery.identity == sources[0][1]
        if local:
            return {"setup_cases": q1_summary(source)}
        return {"setup_cases": [{"source_build_id": entry["build_id"], "scenario": "full_slots"} for _, entry in sources]}

    monkeypatch.setattr(public.release_rolling_upgrade, "verify", setup_rehearsal)
    if local:
        local_gate = importlib.import_module("verify-local-setup-release")
        monkeypatch.setattr(local_gate, "files", tool)

        def layout(candidate, **kwargs):
            assert candidate == target_path.parent
            assert kwargs == {"signing": True, "notices_and_sources": root / notice["path"]}
            return manifest, target_path.read_bytes(), models

        monkeypatch.setattr(public.archive, "_sealed_layout", layout)
        plan = {"schema_version": 1, "kind": local_gate.rolling.LOCAL_026_KIND, "tag": "v0.2.6",
                "target": binding, "candidate": "build/target/build/p", "setup_from": local_gate.rolling.local_026_sources(),
                "setup_receipt": plan["setup_receipt"], "notices_and_sources": notice,
                "data_protection": {**plan["data_protection"], "preserve_policy": local_gate.guard.POLICY, "user_data_changes": [],
                                    "after_activation": local_gate.rolling.AFTER_ACTIVATION}}
        return local_gate, plan, setup
    verifier = asset(root, "var/build-tools/minisign.exe", b"inert fixture verifier")
    return SimpleNamespace(public=public, tool=tool, root=root, plan=plan, verifier=verifier, path=path,
                           originals=[original, other], receipt=receipt, source_index=index,
                           compiled=compiled, setup=setup, online=online_volumes, full=setup_volumes, proof=proof, notice=notice)


def local_verify(fixture, *, digest=None):
    plan = record(fixture.root, ".validation/public.json", fixture.plan)
    return fixture.public.verify_local(fixture.root / plan["path"], digest or plan["sha256"],
                                      fixture.root / fixture.verifier["path"], fixture.verifier["sha256"])


def _repin_index(f, index):
    receipt = json.loads(f.receipt.read_bytes())
    receipt["source_index"]["sha256"] = record(f.root, f.source_index["path"], index)["sha256"]
    f.plan["data_protection"]["source_readers"]["sha256"] = record(f.root, f.receipt, receipt)["sha256"]


@pytest.mark.parametrize("fault", ["missing", "replaced", "different_release"])
def test_prior_promotion_and_setup_without_online_acceptance_cannot_admit_next_release(tool, monkeypatch, fault):
    f = _windows_release(tool, monkeypatch)
    monkeypatch.setattr(tool.subprocess, "run", lambda *_a, **_kw: SimpleNamespace(returncode=0))
    index = json.loads((f.root / f.source_index["path"]).read_bytes())
    ref = index["predecessor"]
    if fault == "missing":
        del ref["online_rehearsal"]
    elif fault == "replaced":
        ref["online_rehearsal"]["sha256"] = "0" * 64
    else:
        ref["online_rehearsal"] = _pinned(f.root, "other.json", {"inert_target": {"version": "0.2.6"}})
    _repin_index(f, index)
    with pytest.raises(ValueError, match="delivered_predecessor"):
        local_verify(f)


@pytest.mark.parametrize("after_local", [True, False])
@pytest.mark.parametrize("fault", ["only_readers", "release_id", "source_commit"])
def test_exact_delivery_not_implied_by_reader_success_or_same_tag(tool, monkeypatch, after_local, fault):
    f = _windows_release(tool, monkeypatch, after_local=after_local)
    monkeypatch.setattr(tool.subprocess, "run", lambda *_a, **_kw: SimpleNamespace(returncode=0))
    if fault == "only_readers":
        index = json.loads((f.root / f.source_index["path"]).read_bytes())
        _repin_index(f, {"schema_version": 1, "sources": index["sources"]})
    elif fault == "release_id":
        f.plan["expected_latest_public"]["release_id"] += 1
    else:
        f.plan["expected_latest_public"]["source_commit"] = "1" * 40
    with pytest.raises(ValueError, match="upgrade_exact_source_index_required|delivered_predecessor"):
        local_verify(f)


@pytest.mark.parametrize("after_local", [True, False])
@pytest.mark.parametrize("fault", ["other_readable", "same_build_other_bytes", "unpublished", "unbound"])
def test_promotion_does_not_substitute_a_repacked_predecessor(tool, monkeypatch, after_local, fault):
    f = _windows_release(tool, monkeypatch, after_local=after_local)
    monkeypatch.setattr(tool.subprocess, "run", lambda *_a, **_kw: SimpleNamespace(returncode=0))
    index = json.loads((f.root / f.source_index["path"]).read_bytes())
    previous = index["predecessor"]
    if fault in {"other_readable", "same_build_other_bytes"}:
        # An internally consistent prior delivery and matching tag, but NOT
        # the program that the new signed offer selects.
        selected = f.originals[int(fault == "other_readable")]
        replacement = f.public.release_upgrade_sources.identity(
            json.loads((f.root / selected["path"]).read_bytes()), f.originals[1]["sha256"])
        index["predecessor"] = _delivery(f.root, f.public, replacement, f.plan["expected_latest_public"])
    else:
        report = previous["offline_verification" if after_local else "published_receipt"]
        artifact = json.loads((f.root / report["path"]).read_bytes())
        if fault == "unpublished":
            artifact["status"] = "verified_draft_not_published"
        else:
            artifact["plan_sha256"] = "e" * 64
        report["sha256"] = record(f.root, report["path"], artifact)["sha256"]
    _repin_index(f, index)
    with pytest.raises(ValueError, match="delivered_predecessor"):
        local_verify(f)


@pytest.mark.parametrize("fault,code", [
    (None, None), ("hybrid", "approval_required"), ("q1_only", "approval_required"),
    ("withdrawn", "approval_required"), ("unbound", "candidate_pin_mismatch"),
    ("migration", "program_only_review"), ("trust", "future_update_trust_mismatch"),
    ("machine_sibling", "026_local_setup_only"), ("reader", "upgrade_evidence_digest_changed"),
    ("a25_reader", "source_reader_natural_exit_unproved"),
    ("a25_codec", "missing, unbound or failed check: protected_rolling_recovery"),
    ("borrowed_gate", "026_frozen_gate_workspace_mismatch"), ("outer_gate", "026_frozen_gate_workspace_mismatch"),
    ("source_root", "026_setup_origin"), ("fresh_only", "026_setup_origin"),
    ("missing_recipe", "026_setup_origin"), ("changed_recipe", "provenance_record_binding_changed"),
    ("volume", "volume differs"), ("executable", "digest differs"),
])
def test_local_026_media_gate_has_no_dependency_on_an_online_offer(tool, monkeypatch, fault, code):
    local, plan, setup = _windows_release(tool, monkeypatch, local=True)
    root = tool.ROOT
    monkeypatch.setattr(tool.subprocess, "run", lambda *_a, **_kw: pytest.fail("Unexpected signer or network activity"))
    if fault == "hybrid":
        plan["assets"] = []
    elif fault == "q1_only":
        plan["setup_from"].pop()
    elif fault == "withdrawn":
        plan["setup_from"].pop(0)
    elif fault == "unbound":
        plan["target"]["manifest_sha256"] = "d" * 64
    elif fault == "migration":
        plan["data_protection"]["user_data_changes"] = ["v3"]
    elif fault == "trust":
        (root / "assets/maintenance/update.json").write_bytes(b"{}")
    elif fault == "reader":
        plan["data_protection"]["source_readers"]["sha256"] = "d" * 64
    elif fault == "a25_reader":
        reader = root / plan["data_protection"]["source_readers"]["path"]
        (reader.parent / "source-002.stdout.log").write_bytes(b"unbound")
    elif fault == "a25_codec":
        edge = root / ".validation/inert-owner-reviews" / local.archive.PUBLIC_025_BUILD
        (edge / "protected_rolling_recovery.json").write_bytes(b"{}")
    elif fault in ("borrowed_gate", "outer_gate"):
        from tests.release.fixtures.maintenance_gate_v2 import write_inert_receipt
        frozen = json.loads((root / plan["candidate"] / "release-source-inputs.json").read_bytes())
        borrowed = write_inert_receipt(root / "build/other" if fault == "borrowed_gate" else root, frozen)
        plan["data_protection"]["gate_receipt"] = borrowed.relative_to(root).as_posix()
    elif fault == "machine_sibling":
        asset(root, Path(setup["path"]).parent / "update.json", b"{}")
    elif fault == "volume":
        asset(root, Path(setup["path"]).parent / "program.zip.001", b"incomplete!!!")
    elif fault == "executable":
        asset(root, setup["path"], b"x" * setup["size_bytes"])
    elif fault in ("source_root", "fresh_only", "missing_recipe", "changed_recipe"):
        receipt = plan["setup_receipt"]
        compiled = json.loads((root / receipt["path"]).read_bytes())
        if fault == "source_root":
            compiled["source_root"] = str(root / plan["candidate"] / "other")
        elif fault == "fresh_only":
            compiled["fresh_only"] = True
        elif fault == "missing_recipe":
            compiled.pop("packaging_recipe")
        else:
            recipe = Path(compiled["packaging_recipe"]["record_path"])
            recipe.write_bytes(recipe.read_bytes() + b" ")
        receipt["sha256"] = record(root, receipt["path"], compiled)["sha256"]
    reference = record(root, ".validation/local/approved.json", plan)
    if code is not None:
        with pytest.raises(ValueError, match=code):
            local.verify_local(Path(reference["path"]), reference["sha256"])
        return
    output = root / ".validation/local/offline-verification.json"
    monkeypatch.setattr(local, "os", SimpleNamespace(name="nt"))
    monkeypatch.setattr(sys, "argv", ["verify-local-setup-release.py", "--plan", reference["path"],
                                    "--plan-sha256", reference["sha256"], "--report", str(output)])
    local.main()
    raw = output.read_bytes()
    report = json.loads(raw.decode("utf-8"))
    with pytest.raises(SystemExit):
        local.main()
    assert output.read_bytes() == raw
    assert report["status"] == local.rolling.LOCAL_026_VERIFIED and report["setup_from"] == plan["setup_from"]
    assert not {"signed_offer_id", "online_from", "upload_assets"}.intersection(report)
    assert [row["role"] for row in report["local_assets"]] == [
        "setup_executable", "setup_volume", "setup_volume", "notices_and_sources"]
    assert report["data_protection"]["setup_cases"] == q1_summary(local.archive.PUBLIC_024_BUILD)
    assert report["data_protection"]["reviewed_codec_build_ids"] == sorted(row["build_id"] for row in plan["setup_from"])


@pytest.mark.parametrize("fault", ["legacy_six", "missing_fresh", "a25_summary", "reviewers", "readers", "swapped_anchors"])
def test_future_hop_rejects_a_local_dossier_outside_q1_three_case_policy(tool, fault):
    public = importlib.import_module("verify-public-github-release")
    gate, root = public.release_rolling_upgrade, tool.ROOT
    target = {"version": "0.2.6", "build_id": "8" * 64, "manifest_sha256": "9" * 64}
    refs = _delivery(root, public, target, gate.Q1_PUBLIC)
    assert gate.delivered_source(root, refs).identity == target
    _, approval = public.release_upgrade_sources.bound_json(root, refs["approved_plan"])
    _, report = public.release_upgrade_sources.bound_json(root, refs["offline_verification"])
    protection = report["data_protection"]
    a25 = public.archive.PUBLIC_025_BUILD
    if fault in {"legacy_six", "missing_fresh"}:
        _, rehearsal = public.release_upgrade_sources.bound_json(root, approval["data_protection"]["setup_rehearsal"])
        if fault == "legacy_six":
            rehearsal["cases"] += [{**case, "source_build_id": a25} for case in rehearsal["cases"]]
        else:
            rehearsal["cases"] = [case for case in rehearsal["cases"] if case["scenario"] != "fresh"]
        ref = _pinned(root, "policy-mismatch-review.json", rehearsal)
        approval["data_protection"]["setup_rehearsal"] = ref
        protection["setup_rehearsal_sha256"] = ref["sha256"]
    elif fault == "a25_summary":
        protection["setup_cases"][0]["source_build_id"] = a25
    elif fault == "reviewers":
        protection["reviewed_codec_build_ids"].remove(a25)
    elif fault == "readers":
        protection["source_readers_sha256"] = "b" * 64
    else:
        protection["protected_origin"]["installation"], protection["online_origin"]["installation"] = (
            protection["online_origin"]["installation"], protection["protected_origin"]["installation"])
    approval_ref = _pinned(root, "approved.json", approval)
    report["plan_sha256"] = approval_ref["sha256"]
    refs = {"approved_plan": approval_ref, "offline_verification": _pinned(root, "policy-mismatch-report.json", report)}
    for online in (False, True):
        with pytest.raises(ValueError, match=gate.ANCESTRY):
            gate._local_delivery(root, refs, online=online)


class PublishedHistory(MockGitHub):
    PAGE_TWO = "/releases?per_page=30&page=2"

    def __init__(self, f):
        super().__init__(f.tool, f.plan)
        self.versions = []
        path = f.root / ".validation/prior/published-receipt.json"
        if path.exists():
            published = json.loads(path.read_bytes())
            self.versions.append({"id": published["release_id"], "tag_name": published["tag"],
                                  "draft": False, "prerelease": False, "assets": list(published["assets"].values())})
        # Keep /latest independent of the list: an editor can change a stable
        # release without making it /latest, or a listing can lose a row.
        self.listed_versions = self.versions.copy()
        self.remove_history_on_patch = False

    def request(self, method, suffix, **kwargs):
        if method == "GET" and suffix == self.PAGE_TWO:
            self.calls.append((method, suffix, None))
            return self.listed_versions.copy()
        value = super().request(method, suffix, **kwargs)
        if method == "GET" and suffix == "/releases?per_page=30&page=1":
            return value + [{"tag_name": f"sovits-deps-inert-{i}", "draft": False, "prerelease": True}
                            for i in range(self.tool.PAGE_SIZE - len(value))]
        if method == "GET" and suffix == "/releases/latest" and value["id"] == self.stable_id and self.versions:
            return {**value, "assets": self.versions[0]["assets"]}
        if method == "PATCH" and self.remove_history_on_patch:
            self.listed_versions.clear()
        return value


@pytest.mark.parametrize("fault", [None, "private", "new_latest", "wrong_source", "bad_range", "unknown_patch",
                                   "local_gap", "same_tag_new_release", "moved_tag", "during_range",
                                   "removed_delta", "same_tag_replaced_control", "asset_during_range", "history_tampered",
                                   "unexpected_during_range", "unlisted_during_range", "unlisted_after_patch"])
def test_public_successor_separate_draft_and_promotion(tool, monkeypatch, fault):
    after_local = fault in {"local_gap", "same_tag_new_release", "moved_tag", "during_range", "unexpected_during_range"}
    f = _windows_release(tool, monkeypatch, after_local=after_local)
    command = importlib.import_module("publish-public-github-release")
    monkeypatch.setattr(command, "public", f.public)
    api = PublishedHistory(f)
    api.public_repo = fault != "private"
    api.stable_tag = "v0.2.4" if after_local else "v0.3.0"
    if after_local:
        api.stable_id = 486164798
        api.stable_commit = "13020ea2980127a12ebb2ad4a41d53ece8be6920"
    monkeypatch.setattr(f.tool.subprocess, "run", lambda *_a, **_kw: SimpleNamespace(returncode=0))
    monkeypatch.setattr(f.tool, "existing_publisher_token", lambda _: None)
    monkeypatch.setattr(f.tool, "GitHub", lambda _: api)
    if fault in {None, "local_gap"}:
        # The generated promotion receipt is necessary but not sufficient.
        gate = f.public.release_rolling_upgrade
        index = json.loads((f.root / f.source_index["path"]).read_bytes())
        prior = gate.delivered_source(f.root, index["predecessor"])
        pins = dict(zip(("approved_plan", "offline_verification"), ({"sha256": sha} for sha in prior.origin_pins)))
        sessions = [{"session_id": "a" * 64, "journal_sha256": prior.journal_sha256}, *prior.prior_sessions]
        history = {"schema_version": 2, "origin": pins, "sessions": sessions}
        prior.require_continuation(history)
        journal = _pinned(f.root, "next-journal.json", {"step": len(sessions)})
        case = {"scenario": "full_slots", "source_build_id": prior.identity["build_id"],
                "artifacts": {"journal": journal, "protected_history": _pinned(f.root, "next-history.json", history)}}
        current = {"version": f.plan["tag"][1:], "build_id": f.plan["build_id"], "manifest_sha256": f.plan["manifest_sha256"]}
        f.plan["data_protection"]["setup_rehearsal"] = _pinned(f.root, "next-review.json", {
            "schema_version": 2, "kind": gate.KIND, "target": current, "cases": [case]})
    reviewed = asset(f.root, ".validation/public.json", json.dumps(f.plan).encode("utf-16" if after_local else "utf-8"))
    evidence = f.root / ".validation/public-attempt"
    args = SimpleNamespace(plan=reviewed["path"], plan_sha256=reviewed["sha256"],
        require_online_from="d" * 64 if fault == "wrong_source" else f.plan["source_build_ids"][0],
        stage_reviewed_draft=True, publish_verified_draft=False, draft_receipt_sha256=None,
        minisign=f.root / f.verifier["path"], minisign_sha256=f.verifier["sha256"],
        credential_manager=None, evidence=evidence)
    if fault == "removed_delta":
        api.versions[0]["assets"] = [row for row in api.versions[0]["assets"] if row["name"] != "delta-001.bin"]
    if fault in {"private", "wrong_source", "removed_delta"}:
        with pytest.raises(ValueError, match="privacy|wrong predecessor|machine upgrade history"):
            command.run(args)
        assert not api.writes()
        return
    assert command.run(args) == 42 and api.draft["draft"]
    assert json.loads((evidence / "draft-receipt.json").read_bytes())["public_predecessor"] == f.plan["expected_latest_public"]
    assert {row["name"] for row in api.draft["assets"]} == {
        row["name"] for row in [*f.plan["assets"], f.setup, *f.full, f.notice]}
    for full, online in zip(f.full, f.online):
        assert (f.root / full["path"]).read_bytes() in api.uploads
        assert (f.root / online["path"]).read_bytes() not in api.uploads
    with pytest.raises(ValueError, match="fresh evidence"):
        command.run(args)
    if fault == "new_latest":
        api.stable_tag = "v0.3.1"
    elif fault == "same_tag_new_release":
        api.stable_id += 1
    elif fault == "moved_tag":
        api.stable_commit = "e" * 40
    elif fault == "same_tag_replaced_control":
        next(row for row in api.versions[0]["assets"] if row["name"] == "update.json")["id"] += 9
    elif fault == "history_tampered":
        draft = json.loads((evidence / "draft-receipt.json").read_bytes())
        draft["machine_history"] = []
        record(evidence, "draft-receipt.json", draft)
    api.unknown_patch = fault == "unknown_patch"
    api.remove_history_on_patch = fault == "unlisted_after_patch"

    def read_range(asset_id, count, span):
        assert api.draft["draft"]
        if fault == "during_range":
            api.stable_id += 1
        if fault == "asset_during_range":
            api.versions[0]["assets"][0]["digest"] = "sha256:" + "0" * 64
        if fault == "unexpected_during_range":
            api.listed_versions.append({"id": 99, "tag_name": "v0.2.7", "draft": False, "prerelease": False})
        if fault == "unlisted_during_range":
            api.listed_versions.clear()
        row = next(row for row in api.draft["assets"] if row["id"] == asset_id)
        assert row["name"].startswith("delta-") and row["name"].endswith(".bin")
        start, end, total = span
        data = f.path(row["name"]).read_bytes()
        assert len(data) == total and 0 < count == end - start + 1 <= 65536
        return (b"wrong" if fault == "bad_range" else data[start:end + 1]), True

    api.read_range = read_range
    args.stage_reviewed_draft, args.publish_verified_draft = False, True
    args.draft_receipt_sha256 = hashlib.sha256((evidence / "draft-receipt.json").read_bytes()).hexdigest()
    if fault and fault != "local_gap":
        with pytest.raises(ValueError, match="latest public release|range digest|unknown|machine upgrade history|approved public draft"):
            command.run(args)
        attempted = api.unknown_patch or api.remove_history_on_patch
        assert (evidence / "publish-intent.json").exists() == attempted
        assert not (evidence / "published-receipt.json").exists()
        assert api.draft["draft"] is not attempted
        if not attempted:
            assert all(method != "PATCH" for method, *_ in api.writes())
            return
    else:
        assert command.run(args) == 42 and not api.draft["draft"]
        patch_at = next(i for i, (method, *_) in enumerate(api.calls) if method == "PATCH")
        assert ("GET", api.PAGE_TWO, None) in api.calls[patch_at + 1:]
        published = evidence / "published-receipt.json"
        assert json.loads(published.read_bytes())["status"] == "published_public_verified"
        assert json.loads(published.read_bytes())["published_release_sha256"] == hashlib.sha256(
            (evidence / "published-release.json").read_bytes()).hexdigest()
        approval = {
            "approved_plan": {k: reviewed[k] for k in ("path", "sha256")},
            "published_receipt": {"path": str(published), "sha256": hashlib.sha256(published.read_bytes()).hexdigest()}}
        with pytest.raises(ValueError, match="delivered_predecessor"):
            gate.delivered_source(f.root, approval)
        delivered = gate.delivered_source(f.root, {**approval,
            "online_rehearsal": _pinned(f.root, "next-online.json", {"inert_target": current})})
        assert delivered.identity == current and delivered.latest == {
            "release_id": 42, "source_commit": f.plan["source_commit"], "tag": f.plan["tag"]}
        assert len(delivered.machine_history) == len(sessions)
        next_step = {"session_id": "b" * 64, "journal_sha256": journal["sha256"]}
        delivered.require_continuation({**history, "sessions": [next_step, *sessions]})
        for wrong in (sessions, [next_step], [{**next_step, "journal_sha256": "9" * 64}, *sessions]):
            with pytest.raises(ValueError, match="delivered_predecessor"):
                delivered.require_continuation({**history, "sessions": wrong})
    with pytest.raises(ValueError, match="unconsumed"):
        command.run(args)
    assert sum(method == "PATCH" for method, *_ in api.writes()) == 1


def test_still_needed_intermediate_machine_release_survives_separate_setup_retirement(public_release):
    f = public_release
    publisher = f.tool
    latest = PublishedHistory(f).versions[0]
    older = {**latest, "tag_name": "v0.2.7", "id": 12, "assets": [dict(row) for row in latest["assets"]]}
    older["assets"].append({"name": "program.zip.001", "id": 151, "size": 999, "state": "uploaded"})
    pins = [{"tag": row["tag_name"], "release_id": row["id"], "assets_sha256": publisher.machine_fingerprint(row["assets"])}
            for row in (older, latest)]
    publisher.validate_machine_history(pins, f.plan["expected_latest_public"])
    older["assets"].pop()
    older["assets"].reverse()
    first = [latest, *[{"tag_name": "sovits-deps-inert", "draft": False, "prerelease": True}] * (publisher.PAGE_SIZE - 1)]
    last = [older]
    pages = SimpleNamespace(request=lambda method, suffix: first if suffix.endswith("page=1") else last)
    assert publisher.matching_releases(pages, f.plan["tag"], machine_history=pins) == []
    for tail in ([], [older, older], [{**older, "draft": True}], [{**older, "assets": older["assets"][1:]}],
                 [{**older, "tag_name": "v0.2.8"}], [{**older, "id": 55}]):
        last = tail
        with pytest.raises(ValueError, match="machine upgrade history"):
            publisher.matching_releases(pages, f.plan["tag"], machine_history=pins)


def test_public_release_verifies_production_contract_but_emits_only_manual_upload_assets(public_release, monkeypatch, capsys):
    f = public_release
    verified, packets = [], []

    def minisign(args, **_kwargs):
        assert args[1:3] == ["-V", "-P"]
        assert Path(args[5]).name in {"update.json", "update-delta.json"}
        assert Path(args[7]).name == Path(args[5]).name + ".minisig"
        verified.append(Path(args[5]).name)
        return SimpleNamespace(returncode=0)

    admit = f.public.archive.admit_layout

    def check_packet(*args, notices_and_sources, **kwargs):
        assert notices_and_sources == f.root / f.notice["path"]
        assert notices_and_sources.read_bytes() == b"inert reviewed sources packet"
        packets.append(notices_and_sources)
        return admit(*args, notices_and_sources=notices_and_sources, **kwargs)

    monkeypatch.setattr(f.tool.subprocess, "run", minisign)
    monkeypatch.setattr(f.public.archive, "admit_layout", check_packet)
    monkeypatch.setattr(f.public, "os", SimpleNamespace(name="nt", path=f.public.os.path))
    plan = record(f.root, ".validation/public.json", f.plan)
    f.public.main(["--plan", plan["path"], "--plan-sha256", plan["sha256"],
                   "--minisign", str(f.root / f.verifier["path"]), "--minisign-sha256", f.verifier["sha256"]])
    result = json.loads(capsys.readouterr().out)
    assert verified == ["update.json", "update-delta.json"] and len(packets) == 1
    assert (result["repository"], result["repository_id"]) == ("fubukinoneco/yichen", 1446563169)
    assert result["status"] == "local_public_release_assets_verified_not_uploaded"
    assert result["data_protection"]["scope"] == "program_only_same_contract"
    assert result["data_protection"]["gate_sha256"] == f.compiled["maintenance_gate"]["receipt_sha256"]
    assert [entry["manifest_sha256"] for entry in result["data_protection"]["setup_from"]] == [
        source["sha256"] for source in f.originals]
    assert result["source_commit"] == f.plan["source_commit"] and result["online_from"] == {
        "build_id": f.plan["source_build_ids"][0], "manifest_sha256": f.plan["source_manifest_sha256"],
    }
    rows = {row["name"]: row for row in result["upload_assets"]}
    assert rows.keys() == {row["name"] for row in [*f.plan["assets"], f.setup, *f.full, f.notice]}
    assert rows[f.setup["name"]]["role"] == "setup_executable"
    for expected, excluded in zip(f.full, result["never_upload_online_framework_zip_parts"]):
        actual = rows[expected["name"]]
        assert actual == {**expected, "role": "setup_volume"}
        assert excluded["name"] == actual["name"] and excluded["sha256"] != actual["sha256"]
    sample = result["anonymous_range_sample"]
    start, end = map(int, sample["range"].removeprefix("bytes=").split("-"))
    data = f.path(sample["name"]).read_bytes()
    assert 0 < start <= end < len(data) and sample["expected_status"] == 206
    assert sample["expected_content_range"] == f"bytes {start}-{end}/{len(data)}"
    assert hashlib.sha256(data[start:end + 1]).hexdigest() == sample["sha256"]


@pytest.mark.parametrize(("fault", "message"), [
    ("plan_digest", "reviewed metadata digest differs"),
    ("repository_id", "exact repository"),
    ("old_or_same_tag", "public successor plan"),
    ("unsupported_extra_asset", "unexpected or missing release attachment"),
    ("source_digest", "source_manifest_digest_changed"),
    ("source_build", "online_source_manifest_build_mismatch"),
    ("prior_reader", "previous_reader_mismatch"),
    ("swapped_readers", "source_reader_natural_exit_unproved"),
    ("missing_data_proof", "public successor plan"),
    ("legacy_schema", "public successor plan"),
    ("missing_setup", "bound per-source readers"),
    ("native_log", "maintenance_gate_stdout_changed"),
    ("collector_changed", "data_guard_rolling_tool_changed:tools/release/collect-setup-rehearsal.py"),
    ("different_gate", "data_guard_unbound_setup"),
    ("signature", "production file-delta signature verification failed"),
    ("unreadable_signed_note", "differs from the deployed updater's schema"),
    ("changed_notice", "release asset digest differs"),
    ("wrong_setup", "compiled Setup does not bind"),
    ("wrong_setup_proof", "full Setup archive is missing its verified seal binding"),
    ("framework_volume_swap", "full Setup volume differs"),
])
def test_public_release_fails_closed_on_binding_errors(public_release, monkeypatch, fault, message):
    f = public_release
    monkeypatch.setattr(f.tool.subprocess, "run", lambda *_a, **_kw: SimpleNamespace(returncode=int(fault == "signature")))
    digest = None
    if fault == "plan_digest":
        digest = "a" * 64
    elif fault == "repository_id":
        f.plan["repository_id"] += 1
    elif fault == "old_or_same_tag":
        f.plan["tag"] = "v0.2.4"
    elif fault == "unsupported_extra_asset":
        f.plan["assets"].append(f.online[0])
    elif fault == "prior_reader":
        proof = f.plan["data_protection"]["source_readers"]
        edge_path = f.receipt.with_name("source-002.stdout.log")
        edge = json.loads(edge_path.read_bytes())
        edge["source_updater_sha256"] = "3" * 64
        receipt = json.loads(f.receipt.read_bytes())
        receipt["readers"][1]["stdout_sha256"] = record(f.root, edge_path, edge)["sha256"]
        proof["sha256"] = record(f.root, f.receipt, receipt)["sha256"]
    elif fault == "swapped_readers":
        receipt = json.loads(f.receipt.read_bytes())
        receipt["readers"].reverse()
        f.plan["data_protection"]["source_readers"]["sha256"] = record(f.root, f.receipt, receipt)["sha256"]
    elif fault == "missing_data_proof":
        del f.plan["data_protection"]
    elif fault == "legacy_schema":
        f.plan.update(schema_version=2, source_manifest=f.originals[0]["path"])
    elif fault == "missing_setup":
        del f.plan["data_protection"]["setup_rehearsal"]
    elif fault == "native_log":
        receipt = f.root / f.plan["data_protection"]["gate_receipt"]
        receipt.with_name("maintenance-contracts.stdout.log").write_bytes(b"synthetic: tests omitted")
    elif fault == "collector_changed":
        path = f.root / "tools/release/collect-setup-rehearsal.py"
        path.write_bytes(path.read_bytes().replace(b"test", b"edit"))
    elif fault == "different_gate":
        f.compiled["maintenance_gate"]["receipt_sha256"] = "b" * 64
        f.plan["setup_receipt"]["sha256"] = record(f.root, f.plan["setup_receipt"]["path"], f.compiled)["sha256"]
    elif fault in ("source_digest", "source_build"):
        original = f.root / f.originals[0]["path"]
        manifest = json.loads(original.read_bytes())
        manifest["build_id" if fault == "source_build" else "another_field"] = "e" * 64
        original.write_text(json.dumps(manifest), encoding="utf-8")
    elif fault == "unreadable_signed_note":
        row = next(row for row in f.plan["assets"] if row["name"] == "update.json")
        bad_note = json.loads(f.path("update.json").read_bytes())
        del bad_note["notice"]
        row.update(record(f.root, row["path"], bad_note))
    elif fault == "changed_notice":
        (f.root / f.notice["path"]).write_bytes(b"X" * f.notice["size_bytes"])
    elif fault == "wrong_setup":
        f.compiled["program_archive"]["manifest_sha256"] = "a" * 64
        f.plan["setup_receipt"]["sha256"] = record(f.root, f.plan["setup_receipt"]["path"], f.compiled)["sha256"]
    elif fault == "wrong_setup_proof":
        record(f.root, f.proof["path"], {"schema_version": 1, "kind": "some_other_receipt"})
    elif fault == "framework_volume_swap":
        (f.root / f.full[0]["path"]).write_bytes((f.root / f.online[0]["path"]).read_bytes())
    with pytest.raises(ValueError, match=message):
        local_verify(f, digest=digest)


@pytest.mark.parametrize("use_q1", [False, True])
def test_public_026_online_edge_is_disabled_even_for_exact_q1(public_release, monkeypatch, use_q1):
    f = public_release
    f.plan["tag"] = "v0.2.6"
    archive = f.public.archive
    f.plan["source_build_ids"] = [archive.PUBLIC_024_BUILD if use_q1 else archive.PUBLIC_025_BUILD]
    f.plan["source_manifest_sha256"] = archive.PUBLIC_024_MANIFEST if use_q1 else archive.PUBLIC_025_MANIFEST
    monkeypatch.setattr(f.tool.subprocess, "run", lambda *_a, **_kw: pytest.fail("Unapproved earlier build reached signature checking"))
    with pytest.raises(ValueError, match="026_local_setup_only"):
        local_verify(f)
    with pytest.raises(ValueError, match="026_local_setup_only"):
        f.tool.validate_release_plan({**f.plan, "schema_version": 2})


@pytest.mark.parametrize("fault", ["owner", "schema", "move", "policy", "trust", "models", "new_root", "alias"])
def test_public_ordinary_upgrade_stops_for_data_or_trust_changes(public_release, fault):
    f = public_release
    guard = f.public.release_data_guard
    previous = json.loads((f.root / f.originals[0]["path"]).read_bytes())
    other = json.loads((f.root / f.originals[1]["path"]).read_bytes())
    candidate = json.loads(f.path("delta-manifest.json").read_bytes())
    if fault == "owner":
        candidate["maintenance"]["persistent_owner_catalog"]["owners"] = ["replaced"]
    elif fault == "schema":
        candidate["maintenance"]["sidecar_schema_matrix"]["fixture"] = True  # distinct from 1
    elif fault == "move":
        candidate["data_directory"] = "different"
    elif fault == "policy":
        candidate["activation"]["maintenance_policy"] = "migrate"
    elif fault in ("trust", "models"):
        path = guard.TRUST if fault == "trust" else guard.MODEL_INVENTORY
        next(row for row in candidate["program_files"] if row["path"] == path)["sha256"] = "a" * 64
    elif fault == "new_root":
        candidate["program_files"].append({"path": "other-root/conflict.bin"})
    else:
        candidate["activation"]["validated_from_build_ids"].append("f" * 64)
    with pytest.raises(ValueError, match="data_guard"):
        guard.check_contracts([previous, other], candidate)
