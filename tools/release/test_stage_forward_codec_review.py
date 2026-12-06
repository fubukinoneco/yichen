import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location("stage_forward", Path(__file__).with_name("stage-forward-codec-review.py"))
stage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(stage)
WIRE_FIXTURE = Path(__file__).resolve().parents[2] / "apps/yichen-maintenance/tests/fixtures/forward-codec-v2-catalog.json"
WIRE_SHA256 = "6ab3d09c94fb7bf958767dd02164087642f9dadaa197a4743a1fb8dc094909ef"


class ForwardCodecReviewTests(unittest.TestCase):
    def test_exact_edge_and_non_migration_boundary(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            source = "e" * 64
            old = {"roots": [], "owners": [], "source_bindings": [
                {"source_id": "s1", "selector": "rust:module", "sha256": "a" * 64}]}
            target = json.loads(json.dumps(old))
            target["source_bindings"][0]["sha256"] = "b" * 64
            raw = stage.canonical(dict(build_id=source, version="0.2.1", maintenance=dict(persistent_owner_catalog=old)))
            (root / "source-manifest.json").write_bytes(raw)
            changes = [["s1", "a" * 64, "b" * 64]]
            approval = dict(reviewer="release-qa", disposition="reviewed_program_only_no_migration",
                            source_build_id=source, source_manifest_sha256=hashlib.sha256(raw).hexdigest(),
                            target_version="0.2.2", target_source_revision="example-source", changes=changes, checks={})
            for check in stage.CHECKS:
                receipt = stage.canonical(dict(status="passed", check=check, target_version="0.2.2",
                    target_source_revision="example-source", source_manifest_sha256=approval["source_manifest_sha256"]))
                (root / (check + ".json")).write_bytes(receipt)
                approval["checks"][check] = hashlib.sha256(receipt).hexdigest()
            def run():
                (root / "approval.json").write_bytes(stage.canonical(approval))
                return stage.prepare(root, source, "0.2.2", "example-source", target)
            files = run()
            self.assertEqual(set(files), {"review.json", "evidence.json"})
            doc = json.loads(files["review.json"])
            self.assertEqual(doc["changes"], changes)
            self.assertEqual(doc["evidence_sha256"], hashlib.sha256(files["evidence.json"]).hexdigest())
            target["owners"].append("new-owner")
            with self.assertRaisesRegex(ValueError, "typed data owners"):
                run()
            target["owners"].clear()
            approval["changes"] = []
            with self.assertRaisesRegex(ValueError, "unreviewed"):
                run()
            approval["changes"] = changes
            (root / "old_data_readback.json").write_bytes(b'{"status":"failed"}')
            with self.assertRaisesRegex(ValueError, "failed check"):
                run()

    def test_official_extension_stages_exact_v2_bytes_and_rejects_unreviewed_paths(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            reviews = root / "reviews"
            source = "a" * 64
            folder = reviews / source
            folder.mkdir(parents=True)
            candidate = root / "program"
            candidate.mkdir()
            target = json.loads(WIRE_FIXTURE.read_text(encoding="utf-8"))
            old = json.loads(json.dumps(target))
            old["source_bindings"].pop()
            old["source_bindings"][0]["sha256"] = "a" * 64
            old["owners"][0]["leaves"].pop()
            revision = "source-export:fixture"
            raw = stage.canonical(dict(build_id=source, version="0.2.2", maintenance=dict(persistent_owner_catalog=old)))
            (folder / "source-manifest.json").write_bytes(raw)
            (candidate / "yichen-release-manifest.json").write_bytes(stage.canonical(dict(
                version="0.2.3", distribution="portable-release", package_profile="official",
                temporary_auth_bypass_capable=False)))
            approval = dict(reviewer="release-qa", disposition="reviewed_program_only_no_migration",
                            source_build_id=source, source_manifest_sha256=hashlib.sha256(raw).hexdigest(),
                            target_version="0.2.3", target_source_revision=revision,
                            target_package_profile="official", target_catalog_sha256=stage.catalog_digest(target),
                            changes=[["s1", "a" * 64, "b" * 64]], added_sources=["s2"],
                            added_leaves=[["fixture.owner", "next"]], checks={})

            def record(check, **overrides):
                data = dict(status="passed", check=check, target_version="0.2.3", target_source_revision=revision,
                            source_manifest_sha256=approval["source_manifest_sha256"], target_package_profile="official",
                            target_catalog_sha256=approval["target_catalog_sha256"])
                data.update(overrides)
                raw_receipt = stage.canonical(data)
                (folder / (check + ".json")).write_bytes(raw_receipt)
                approval["checks"][check] = hashlib.sha256(raw_receipt).hexdigest()

            def save():
                (folder / "approval.json").write_bytes(stage.canonical(approval))

            def run():
                save()
                return stage.prepare(folder, source, "0.2.3", revision, target, "official")

            for check in stage.CHECKS:
                record(check)
            save()
            with patch("sys.argv", ["stage-forward-codec-review", "--reviews", str(reviews),
                       "--candidate", str(candidate), "--catalog", str(WIRE_FIXTURE), "--target-version", "0.2.3",
                       "--revision", revision, "--from-build", source]):
                stage.main()
            proof = candidate / "docs/maintenance/forward" / source / "review.json"
            evidence = proof.with_name("evidence.json")
            doc = json.loads(proof.read_bytes())
            self.assertEqual(doc["evidence_sha256"], hashlib.sha256(evidence.read_bytes()).hexdigest())
            self.assertEqual(doc["source_manifest_sha256"], hashlib.sha256(raw).hexdigest())
            # Normalize only the unrelated evidence and source wire hashes. Rust
            # serializes the same projection in the shared-byte fixture test.
            doc.update(source_manifest_sha256="e" * 64, evidence_sha256="f" * 64)
            self.assertEqual(hashlib.sha256(stage.canonical(doc)).hexdigest(), WIRE_SHA256)

            approval["added_sources"] = []
            with self.assertRaisesRegex(ValueError, "unreviewed"):
                run()
            approval["added_sources"] = ["s2"]
            leaf = target["owners"][0]["leaves"][1]
            leaf["root_binding"]["paths"] = ["FIXTURE/V1.json"]
            with self.assertRaisesRegex(ValueError, "overlap"):
                run()
            leaf["root_binding"]["paths"] = ["fixture/next.json"]
            record("new_data_reopened", target_catalog_sha256="0" * 64)
            with self.assertRaisesRegex(ValueError, "unbound or failed check"):
                run()
