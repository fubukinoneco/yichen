from contextlib import redirect_stdout
from copy import deepcopy
import io
from pathlib import Path
import unittest
from unittest.mock import patch

import a13_upgrade_preflight as preflight
from tools.release.release_provenance import digest


class UpgradePreflightTests(unittest.TestCase):
    def assert_hold(self, reason, key, check, *args):
        with self.assertRaises(preflight.Hold) as caught:
            check(*args)
        self.assertEqual((caught.exception.reason, caught.exception.key), (reason, key))

    def test_activation_declaration_rejects_extra_missing_and_mistyped_fields(self):
        target_build = "a" * 64
        for side, version, build, predecessor in (("source", "0.2.1", preflight.SOURCE_BUILD, "b" * 64),
                                                   ("target", preflight.TARGET_VERSION, target_build, preflight.SOURCE_BUILD)):
            activation = {"schema_version": 1, "startup_protocol": 2, "maintenance_policy": "program_only_no_migration",
                          "selection": "whole_release", "validated_from_build_ids": [predecessor]}
            manifest = {"schema_version": 2, "version": version, "product": "\u6613\u8fb0", "platform": "windows-x86_64",
                        "executable": "yichen.exe", "data_directory": "data", "distribution": "portable-release",
                        "release_channel": "internal", "release_role": "update", "package_profile": "internal",
                        "temporary_auth_bypass_capable": False, "build_id": build, "activation": activation,
                        "program_files": [{"path": name, "size_bytes": 1, "sha256": "c" * 64}
                                          for name in (preflight.MODEL_CATALOG, preflight.SNAPSHOT)]}
            key = f"{side}.activation"
            # This is only the manifest subcheck; a well-shaped declaration does not authorize the CLI.
            self.assertEqual(preflight.check_manifest(manifest, side, version)["path"], preflight.SNAPSHOT)
            self.assert_hold("manifest_mismatch", key, preflight.check_manifest,
                             {**manifest, "activation": {**activation, "unexpected_test_only": True}}, side, version)
            for field in activation:
                with self.subTest(side=side, missing=field):
                    without = {name: value for name, value in activation.items() if name != field}
                    self.assert_hold("manifest_mismatch", f"{key}.{field}", preflight.check_manifest,
                                     {**manifest, "activation": without}, side, version)
            invalid = [("schema_version", True), ("startup_protocol", 2.0),
                       ("validated_from_build_ids", predecessor), ("validated_from_build_ids", [True]),
                       ("validated_from_build_ids", []), ("validated_from_build_ids", [predecessor, predecessor])]
            if side == "target":
                invalid.append(("validated_from_build_ids", [target_build]))
            for field, value in invalid:
                with self.subTest(side=side, field=field, value=value):
                    self.assert_hold("manifest_mismatch", f"{key}.{field}", preflight.check_manifest,
                                     {**manifest, "activation": {**activation, field: value}}, side, version)

    def test_review_names_exact_missing_key_and_never_confers_admission(self):
        support = "c" * 64
        review = {"schema_version": 1, "source_build_id": preflight.SOURCE_BUILD,
                  "source_manifest_sha256": preflight.SOURCE_MANIFEST, "target_version": "0.2.2",
                  "target_support_sha256": None, "evidence": []}
        keys = ["leaf:x/items", "source:s0250"]
        self.assert_hold("review_empty", "review.evidence", preflight.check_review, review, support, keys)
        review["target_support_sha256"] = "d" * 64
        review["evidence"] = [{"item": keys[0], "evidence_sha256": "e" * 64}]
        self.assert_hold("review_mismatch", "review.target_support_sha256", preflight.check_review, review, support, keys)
        review["target_support_sha256"] = support
        self.assert_hold("review_mismatch", keys[1], preflight.check_review, review, support, keys)
        review["evidence"].append({"item": keys[1], "evidence_sha256": "e" * 64})
        self.assert_hold("review_untrusted", "review.evidence", preflight.check_review, review, support, keys)
        review["reviewer"] = "release-qa"
        self.assert_hold("review_mismatch", "review", preflight.check_review, review, support, keys)

    def test_closure_covers_nested_format_root_and_transitive_dependencies(self):
        def leaf(key, dependencies):
            return {"leaf_id": key, "parent": None, "scope_binding": "workspace", "preservation": "authoritative",
                    "admission_status": "same_contract_only", "dependencies": dependencies,
                    "root_binding": {"root_id": "APP_DATA", "paths": [key], "construction_sources": ["s0001"]},
                    "writer_bindings": ["s0001"], "reader_bindings": ["s0001"], "codec_bindings": ["s0001"],
                    "format_descriptor": {"kind": "opaque_bytes"}, "probe_binding": {"reader_bindings": ["s0001"]}}

        old = {"schema_version": 1, "product": "yichen", "coverage_profile": "fixture",
               "roots": [{"root_id": "APP_DATA", "construction_sources": ["s0001"]},
                         {"root_id": "EXTERNAL", "construction_sources": ["s0250"]}],
               "source_bindings": [{"source_id": "s0001", "path": "core/root.py", "sha256": "a" * 64},
                                   {"source_id": "s0250", "path": "core/format.py", "sha256": "a" * 64}],
               "owners": [{"owner": "x", "leaves": [leaf("items", []), leaf("reader", ["leaf:x/items"]),
                                                    leaf("replay", ["leaf:x/reader"]), leaf("root-reader", ["root:EXTERNAL"]),
                                                    leaf("untouched", [])]}]}
        old["owners"][0]["leaves"][0]["format_descriptor"] = {
            "kind": "tuple", "fields": [{"name": "version", "descriptor": {"kind": "integer", "source_bindings": ["s0250"]}}]}
        new = deepcopy(old)
        new["source_bindings"][1]["sha256"] = "b" * 64
        self.assertEqual(preflight.affected_keys(old, new),
                         ["leaf:x/items", "leaf:x/reader", "leaf:x/replay", "leaf:x/root-reader", "root:EXTERNAL", "source:s0250"])
        new["owners"][0]["leaves"][0]["root_binding"]["paths"] = ["relocated"]
        self.assert_hold("data_contract_mismatch", "leaf:x/items.root_binding", preflight.affected_keys, old, new)

    def test_review_must_match_the_targets_source_snapshot(self):
        target_path, source_root = Path("p/target.json"), Path("source")
        catalog, review = {"fixture": "catalog"}, {"fixture": "review"}
        snapshot = {"schema_version": 1, "scope": "first_party_build_sources_and_locks", "source_revision": "fixture",
                    "files": [{"path": name, "sha256": "a" * 64, "size_bytes": 42}
                              for name in (preflight.CATALOG, preflight.REVIEW)]}
        snapshot["inputs_sha256"] = digest(snapshot)
        manifest_row = {"sha256": "b" * 64, "size_bytes": 50}
        with patch.object(preflight, "read_control", side_effect=[(snapshot, "b" * 64, 50),
                          (catalog, "a" * 64, 42), (review, "f" * 64, 42)]) as read:
            self.assert_hold("review_mismatch", preflight.REVIEW, preflight.supplied_review,
                             target_path, source_root, manifest_row, catalog)
        self.assertEqual([call.args[0] for call in read.call_args_list],
                         [target_path.with_name(preflight.SNAPSHOT), source_root / preflight.CATALOG, source_root / preflight.REVIEW])

    def test_cli_uses_blocked_exit_and_names_what_was_not_checked(self):
        output = io.StringIO()
        unreadable = preflight.Hold("input_invalid", "source_manifest", "Missing manifest.")
        with patch.object(preflight, "read_control", side_effect=unreadable), redirect_stdout(output):
            result = preflight.main(["--source-manifest", "old.json", "--target-manifest", "new.json"])
        self.assertEqual(result, 2)
        self.assertIn("Upgrade on hold [input_invalid] (source_manifest)", output.getvalue())
        self.assertIn("not_checked: trusted approval", output.getvalue())


if __name__ == "__main__":
    unittest.main()
