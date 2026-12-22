"""Isolated artificial policy and evidence, never a release input."""
import hashlib
import importlib
import json
from pathlib import Path


def q1_summary(build_id):
    return [{"source_build_id": build_id, "scenario": role}
            for role in ("fresh", "protected_local_024", "upgraded")]


def q1_cases(existing):
    """Model an already verified dossier in tests that inspect just one lane."""
    return [existing if row["scenario"] == existing["scenario"] else
            {**row, "installation": f"I:\\isolated\\{row['scenario']}", "artifacts": {}}
            for row in q1_summary(existing["source_build_id"])]


def stage_pair(root: Path, monkeypatch, predecessors, target):
    stage = importlib.import_module("stage-forward-codec-review")
    local = stage.local
    fixture = root / ".validation/inert-local-policy"
    monkeypatch.setattr(local, "ROOT", fixture)
    identities = [{**{k: source[k] for k in ("version", "build_id")},
                   "manifest_sha256": hashlib.sha256(raw).hexdigest()} for source, raw in predecessors]
    hashes = {"source_support_sha256": local.typed_digest(predecessors[0][0]["maintenance"]),
              "target_support_sha256": local.typed_digest(target["maintenance"])}
    path = fixture / local.POLICY_FILE
    path.parent.mkdir(parents=True)
    path.write_bytes(stage.canonical({"schema_version": 1, "target_version": local.VERSION,
                                     "predecessors": identities, **hashes}))
    reviews = {}
    for identity, (_, raw) in zip(identities, predecessors):
        build = identity["build_id"]
        folder = root / ".validation/inert-owner-reviews" / build
        folder.mkdir(parents=True)
        (folder / "source-manifest.json").write_bytes(raw)
        binding = {"source_manifest_sha256": identity["manifest_sha256"], "target_version": local.VERSION,
                   "target_source_revision": target["source_revision"], **hashes}
        checks = {}
        for check in stage.required_checks(local.VERSION):
            proof = stage.canonical({**binding, "status": "passed", "check": check})
            (folder / f"{check}.json").write_bytes(proof)
            checks[check] = hashlib.sha256(proof).hexdigest()
        approval = stage.canonical({**binding, "source_build_id": build, "reviewer": "inert-fixture",
                                    "disposition": local.DISPOSITION, "checks": checks})
        (folder / "approval.json").write_bytes(approval)
        documents = stage.prepare(folder, build, local.VERSION, target["source_revision"],
                                  target["maintenance"]["persistent_owner_catalog"])
        assert json.loads(documents["review.json"])["kind"] == local.KIND
        target["program_files"].extend({"path": f"docs/maintenance/forward/{build}/{name}",
                                        "size_bytes": len(member), "sha256": hashlib.sha256(member).hexdigest()}
                                       for name, member in documents.items())
        reviews[build] = {"path": (folder / "approval.json").relative_to(root).as_posix(),
                          "sha256": hashlib.sha256(approval).hexdigest()}
    return reviews
