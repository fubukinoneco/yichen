from copy import deepcopy
from pathlib import Path
import unittest
from unittest.mock import patch

import release_inheritance_plan as planner
from tools.architecture.check_release_schema_matrix import CATALOG_PROFILE, CATALOG_ROOTS


SOURCE_SHA = "a" * 64
TARGET_SHA = "b" * 64
FIRST = "leaf:yichen.alpha/first"
CHILD = "leaf:yichen.alpha/child"
DEPENDENT = "leaf:yichen.beta/use"
OTHER = "leaf:yichen.other/opaque"
NOTEBOOK = "leaf:yichen.notebook/sqlite"


def leaf(name, path, root="DATA", **overrides):
    return {"leaf_id": name, "parent": None, "root_binding": {"root_id": root, "paths": [path], "construction_sources": ["s1"]},
            "scope_binding": "data_root", "writer_bindings": ["s1"], "reader_bindings": ["s1"],
            "format_descriptor": {"kind": "unversioned_codec"}, "codec_bindings": ["s1"], "dependencies": [],
            "preservation": "authoritative", "admission_status": "same_contract_only",
            "probe_binding": {"reader_bindings": ["s1"], "runtime_status": "not_runtime_verified", "gap": "fixture"},
            **overrides}


def support():
    sources = [{"source_id": f"s{i}", "path": "crates/yichen-runtime/src/data_root.rs",
                "selector": f"rust:fn:entry_{i}", "sha256": str(i) * 64} for i in range(1, 7)]
    roots = [{"root_id": key, "backup_scope": scope, "path_template": "stub/" + key.lower(),
              "construction_sources": ["s2" if key == "DATA" else "s1"]} for key, scope in sorted(CATALOG_ROOTS.items())]
    first = leaf("first", "alpha/state.json", "IDENTITY", reader_bindings=["s3"], writer_bindings=["s4"], codec_bindings=["s5"],
                 format_descriptor={"kind": "tuple", "fields": [{"name": "version", "descriptor": {
                     "kind": "integer", "read_versions": [1], "write_versions": [1], "source_bindings": ["s3"]}}]})
    first["root_binding"]["construction_sources"] = ["s6"]
    catalog = {"schema_version": 1, "product": "yichen", "coverage_profile": CATALOG_PROFILE, "roots": roots,
               "source_bindings": sources, "owners": [
                   {"owner": "yichen.alpha", "leaves": [leaf("child", "alpha/child.json", "IDENTITY", parent="first"), first]},
                   {"owner": "yichen.beta", "leaves": [leaf("use", "beta/state.json", dependencies=[FIRST])]},
                   {"owner": "yichen.notebook", "leaves": [leaf("sqlite", "notes.sqlite3", "IDENTITY")]},
                   {"owner": "yichen.other", "leaves": [leaf("opaque", "same-owner", "OS_PROTECTED", admission_status="not_composed")]},
               ]}
    postgres = {"schema_version": 1, "product": "yichen", "platform": "windows-x86_64", "postgres_major_version": 17,
                "database_scopes": {"workspace": {"minimum_readable": 0,
                    "modules": [{"module": "yichen.alpha", "target_version": 1}]}}}
    families = [
        ("beichen.runtime_state", "sqlite", "runtime_state"),
        ("yichen.component_instance_metadata", "json", "component_instance_metadata"),
        ("yichen.component_user_data.document", "chunked_files", "document"),
        ("yichen.multimedia", "json", "playlists"),
        ("yichen.notebook", "sqlite", "notebook"),
        ("yichen.personal_pixel_room", "sqlite", "personal_pixel_room"),
        ("yichen.research_reader", "json", "research_reader_state"),
        ("yichen.transfer.conversation_receive_cache", "json", "receive_cache"),
        ("yichen.transfer.conversation_submitted_media", "json", "submitted_media"),
    ]
    sidecars = {"schema_version": 2, "families": [
        {"owner": owner, "engine": engine, "schema_name": name, "target_version": 2 if name == "notebook" else 1}
        for owner, engine, name in families]}
    return {**planner.SUPPORT_METADATA, planner.CATALOG: catalog, planner.POSTGRES: postgres,
            planner.SIDECARS: sidecars}


def manifest(version, build, release_support, predecessors):
    files = [*sorted(planner.REQUIRED_MEMBERS), "runtime/worker/worker.exe"]
    return {**planner.PROFILE, "version": version, "build_id": build,
            "release_role": "update" if predecessors else "baseline", "built_at_utc": "2026-12-01T00:00:00Z",
            "source_revision": "fixture", "runtime_directories": ["runtime/worker"],
            "maintenance": release_support, "activation": {**planner.ACTIVATION, "validated_from_build_ids": predecessors},
            "program_files": [{"path": path, "size_bytes": 1, "sha256": "1" * 64} for path in files]}


class InheritancePlanTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.before = support()

    def setUp(self):
        self.old = deepcopy(self.before)
        self.new = deepcopy(self.before)
        self.source = manifest("0.2.6", "c" * 64, self.old, [])

    def projected(self):
        return planner.plan(self.source, SOURCE_SHA, projected=self.new, target_version="0.2.7")

    def test_identical_typed_declarations_only_allow_conditional_reuse(self):
        self.old[planner.CATALOG]["source_bindings"][0]["value"] = None
        report = self.projected()
        self.assertEqual(report["review"]["route"], "same_typed_support")
        self.assertNotIn("source_acceptance_scope", report["review"])
        self.assertFalse(report["runtime_verified"])
        self.assertEqual(report["source"]["support_sha256"], report["target"]["support_sha256"])
        self.assertEqual(report["package_controls"]["status"], planner.UNKNOWN)
        self.assertEqual(report["boundaries"][FIRST]["recommendation"], "conditionally_reuse_prior_evidence")
        self.assertEqual(report["boundaries"][OTHER]["recommendation"], "unknown_not_composed")
        self.assertIn("value", self.old[planner.CATALOG]["source_bindings"][0])

    def test_source_changes_propagate_through_roles_parents_explicit_dependencies(self):
        for key in ("s3", "s4", "s5", "s6"):
            binding = next(row for row in self.new[planner.CATALOG]["source_bindings"] if row["source_id"] == key)
            binding["sha256"] = "e" * 64
        report = self.projected()
        delta = report["boundaries"]
        self.assertEqual(delta[FIRST]["delta"], "same")
        self.assertEqual({(x["role"], x["item"]) for x in delta[FIRST]["via"]}, {
            ("reader", "source:s3"), ("format", "source:s3"), ("writer", "source:s4"),
            ("codec", "source:s5"), ("initializer_or_path", "source:s6"),
        })
        self.assertIn({"role": "parent", "item": FIRST}, delta[CHILD]["via"])
        self.assertIn({"role": "dependency", "item": FIRST}, delta[DEPENDENT]["via"])
        self.assertEqual(delta[NOTEBOOK]["boundary"], "unchanged_declared")
        self.assertEqual(report["review"]["route"], "candidate_for_hash_only_review")
        self.assertEqual(len(report["review"]["required_codec_review_checks"]), 4)

    def test_physical_data_root_propagates_without_claiming_backup_of_external_root(self):
        self.new[planner.CATALOG]["source_bindings"][1]["sha256"] = "e" * 64
        delta = self.projected()["boundaries"]
        self.assertEqual(delta["root:IDENTITY"]["via"], [{"role": "whole_data_root", "item": "root:DATA"}])
        self.assertEqual(delta[NOTEBOOK]["recommendation"], "revalidate")
        self.assertEqual(delta[OTHER]["backup_scope"], "os_protected_store")
        self.assertEqual(delta[OTHER]["boundary"], "unchanged_declared")

    def test_uncomposed_dependency_does_not_qualify_for_evidence_reuse(self):
        for previous in (self.old, self.new):
            previous[planner.CATALOG]["owners"][1]["leaves"][0]["dependencies"].append(OTHER)
        result = self.projected()["boundaries"][DEPENDENT]
        self.assertEqual(result["boundary"], "unchanged_declared")
        self.assertEqual(result["recommendation"], "unknown_not_composed")
        self.assertEqual(result["via_uncomposed"], [{"role": "dependency", "item": OTHER}])

    def test_new_alias_and_old_removed_dependency_are_not_silently_independent(self):
        first_owner, second_owner, *_ = self.new[planner.CATALOG]["owners"]
        first_owner["leaves"].append(leaf("new", "Alpha/{file}", "IDENTITY"))
        second_owner["leaves"][0]["dependencies"] = []
        report = self.projected()
        delta = report["boundaries"]
        self.assertIn({"role": "possible_path_overlap", "item": "leaf:yichen.alpha/new"}, delta[FIRST]["via"])
        self.assertIn({"role": "dependency", "item": FIRST}, delta[DEPENDENT]["via"])
        self.assertEqual(report["review"]["route"], "specialist_review_required")

    def test_independent_postgres_and_sidecar_version_changes(self):
        pg = self.new[planner.POSTGRES]["database_scopes"]["workspace"]["modules"][0]
        pg["target_version"] += 1
        notebook = next(row for row in self.new[planner.SIDECARS]["families"] if row["owner"] == "yichen.notebook")
        notebook["target_version"] += 1
        delta = self.projected()["boundaries"]
        self.assertEqual(delta["postgres:workspace"]["boundary"], "affected")
        self.assertEqual(delta["postgres:workspace/yichen.alpha"]["before_version"], 1)
        self.assertIn({"role": "postgres_schema", "item": "postgres:workspace"}, delta[FIRST]["via"])
        self.assertEqual(delta[NOTEBOOK]["via"], [{"role": "sidecar_schema", "item": "sidecar:yichen.notebook"}])

    def test_fail_closed_on_unknown_declarations_and_unbound_packages(self):
        invalid = deepcopy(self.old)
        invalid["unknown_field"] = 1
        with self.assertRaisesRegex(ValueError, "maintenance declaration"):
            planner.checked_support(invalid)
        invalid = deepcopy(self.old)
        invalid[planner.CATALOG]["owners"][1]["leaves"][0]["dependencies"] = ["leaf:missing/owner"]
        with self.assertRaisesRegex(ValueError, "unresolved dependency"):
            planner.checked_support(invalid)
        invalid[planner.SIDECARS]["families"].pop()
        with self.assertRaisesRegex(ValueError, "sidecar matrix"):
            planner.checked_support(invalid)
        target = manifest("0.2.7", "d" * 64, self.new, ["e" * 64])
        with self.assertRaisesRegex(ValueError, "source not declared"):
            planner.plan(self.source, SOURCE_SHA, target=target, target_sha=TARGET_SHA)
        with self.assertRaisesRegex(ValueError, "outside live data"):
            planner.input_path(Path(planner.ROOT / "build/data" / planner.MANIFEST), manifest=True)

    def test_sealed_report_tracks_program_controls_without_proving_execution(self):
        target = manifest("0.2.7", "d" * 64, self.new, [self.source["build_id"]])
        target["program_files"].append({"path": "extra/readme.txt", "size_bytes": 2, "sha256": "2" * 64})
        for row in target["program_files"]:
            if row["path"] in {"runtime/maintenance/update.json", "runtime/worker/worker.exe"}:
                row["sha256"] = "2" * 64
        report = planner.plan(self.source, SOURCE_SHA, target=target, target_sha=TARGET_SHA)
        self.assertFalse(report["runtime_verified"])
        controls = report["package_controls"]
        self.assertEqual(controls["new_program_roots"], ["extra"])
        self.assertEqual(controls["members"]["runtime/maintenance/update.json"], "changed")
        self.assertEqual(controls["declared_runtime_members"], {"runtime/worker": "changed"})
        self.assertEqual(controls["predecessor_binding"], "candidate_declares_source_not_reader_proof")

    def test_exact_026_retains_two_offline_sources_but_only_three_q1_live_cases(self):
        self.new = planner.local.expected_support(self.old, self.new[planner.CATALOG])
        q1 = manifest("0.2.4", "c" * 64, self.old, [])
        a25 = manifest("0.2.5", "d" * 64, self.old, [q1["build_id"]])
        a25_sha = "e" * 64
        pin = {"predecessors": [
                    {"version": row["version"], "build_id": row["build_id"], "manifest_sha256": sha}
                    for row, sha in ((q1, SOURCE_SHA), (a25, a25_sha))],
               "source_support_sha256": planner.local.typed_digest(self.old),
               "target_support_sha256": planner.local.typed_digest(self.new)}
        target = manifest("0.2.6", "f" * 64, self.new, [q1["build_id"], a25["build_id"]])
        with patch.object(planner.local, "policy", return_value=pin):
            q1_review = planner.plan(q1, SOURCE_SHA, projected=self.new, target_version="0.2.6")["review"]
            a25_report = planner.plan(a25, a25_sha, target=target, target_sha=TARGET_SHA)
            a25_review = a25_report["review"]
            for review in (q1_review, a25_review):
                self.assertEqual(review["route"], "exact_local_026_setup_only")
                self.assertTrue(review["target_support_matches_policy"])
                self.assertEqual(len(review["required_codec_review_checks"]), 6)
                self.assertEqual(review["required_setup_cases_total"], 3)
            self.assertEqual(q1_review["source_acceptance_scope"], "offline_and_live_required")
            self.assertEqual(q1_review["required_setup_cases_this_edge"], ["fresh", "upgraded", "protected_local_024"])
            self.assertEqual(q1_review["required_successor_origins"], {
                "online_origin": "upgraded", "protected_origin": "protected_local_024"})
            self.assertEqual(a25_review["source_acceptance_scope"], "offline_compatibility_only")
            self.assertEqual(a25_review["required_setup_cases_this_edge"], [])
            self.assertEqual(a25_review["required_successor_origins"], {})
            self.assertFalse(a25_report["runtime_verified"])
            with self.assertRaisesRegex(ValueError, planner.local.ERROR):
                planner.plan(a25, SOURCE_SHA, target=target, target_sha=TARGET_SHA)
            target["activation"]["validated_from_build_ids"] = [q1["build_id"]]
            with self.assertRaisesRegex(ValueError, planner.local.ERROR):
                planner.plan(q1, SOURCE_SHA, target=target, target_sha=TARGET_SHA)
            self.new[planner.CATALOG]["source_bindings"][1]["sha256"] = "e" * 64
            report = planner.plan(q1, SOURCE_SHA, projected=self.new, target_version="0.2.6")
            self.assertEqual(report["status"], "hold_target_support_pin_mismatch")


if __name__ == "__main__":
    unittest.main()
