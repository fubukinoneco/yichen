from __future__ import annotations

import importlib.util
import py_compile
import sys
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tools/verify/resource-index-native-e2e.py"
SPEC = importlib.util.spec_from_file_location("resource_index_native_e2e", SCRIPT)
assert SPEC is not None and SPEC.loader is not None
HARNESS = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = HARNESS
SPEC.loader.exec_module(HARNESS)


def test_harness_py_compiles_and_exposes_usage(tmp_path: Path) -> None:
    py_compile.compile(
        str(SCRIPT), cfile=str(tmp_path / "resource-index-native-e2e.pyc"), doraise=True
    )
    usage = HARNESS.parser_arguments().format_help()
    assert "--candidate-root" in usage
    assert "--evidence-jsonl" in usage
    assert "--project-root" not in usage


def test_agent_bridge_envelope_accepts_current_data_and_explicit_legacy_result() -> None:
    current_force = {
        "ok": True,
        "data": {"batch": {"batch_id": "batch-current"}},
    }
    legacy_activity = {
        "ok": True,
        "result": {"activities": [{"batch": {"batch_id": "batch-legacy"}}]},
    }

    assert HARNESS.result_of(current_force, "force") == current_force["data"]
    assert HARNESS.result_of(legacy_activity, "activity") == legacy_activity["result"]


@pytest.mark.parametrize(
    "response",
    [
        {"ok": True},
        {"ok": True, "data": {}, "result": {}},
        {"ok": True, "data": {}, "error": {"code": "agent.failed"}},
        {"ok": False, "data": {}},
        {"ok": 1, "data": {}},
    ],
)
def test_agent_bridge_envelope_rejects_missing_ambiguous_or_error_shapes(
    response: dict,
) -> None:
    with pytest.raises(HARNESS.ContractFailure, match="envelope is invalid"):
        HARNESS.result_of(response, "activity")


def test_mixed_fixture_and_managed_metadata_are_fenced(tmp_path: Path) -> None:
    fixture = tmp_path / "fixture"
    fixture.mkdir()
    (fixture / "book.txt").write_text(
        "YICHEN_NATIVE_E2E_TEST_CORPUS_SENTINEL", encoding="utf-8"
    )
    (fixture / "cover.bin").write_bytes(b"unsupported")
    fences = HARNESS.inventory(fixture)
    HARNESS.validate_mixed_fixture(
        fixture, fences, "YICHEN_NATIVE_E2E_TEST_CORPUS_SENTINEL"
    )

    managed = tmp_path / "managed"
    managed.mkdir()
    for fence in fences:
        source = fixture / fence.relative_path
        target = managed / fence.relative_path
        target.write_bytes(source.read_bytes())
    (managed / ".yichen-resource.json").write_text("{}", encoding="utf-8")
    assert HARNESS.inventory_fenced_files(managed, fences) == fences


def test_mixed_fixture_requires_query_sentinel(tmp_path: Path) -> None:
    (tmp_path / "book.txt").write_text("different text", encoding="utf-8")
    (tmp_path / "cover.bin").write_bytes(b"unsupported")
    with pytest.raises(ValueError, match="query text"):
        HARNESS.validate_mixed_fixture(tmp_path, HARNESS.inventory(tmp_path), "needle")


def _stage1_projection() -> dict:
    return {
        "stage1_direct_reviews": [
            {
                "session_id": "session-1",
                "generation": 4,
                "frozen_schema": {
                    "field_contracts": [
                        {"field_id": "title", "unknown_policy": "forbidden"}
                    ]
                },
                "units": [
                    {
                        "review_binding": {
                            "entry_id": "entry-1",
                            "unit_id": "item-unit",
                            "payload_sha256": "a" * 64,
                            "operator_revision": 2,
                        },
                        "boundary": {"mechanical_label": "Book"},
                        "fact": {
                            "target": {
                                "target_id": "item-1",
                                "target_kind": "item",
                                "source_draft_revision": 3,
                                "identity_state": "confirmed",
                                "identity_candidate": {"canonical_name": "Book"},
                                "identity_verification": "confirmed",
                                "identity_verification_candidate": None,
                                "identity_verification_sources": [{"uri": "test://identity"}],
                                "classification_state": "known",
                                "classification_id": "document",
                                "classification_verification": "confirmed",
                                "classification_verification_id": None,
                                "classification_verification_sources": [
                                    {"uri": "test://classification"}
                                ],
                            },
                            "fields": [
                                {
                                    "field_id": "title",
                                    "research_state": "known",
                                    "candidate_value": "Book",
                                    "verification_state": "confirmed",
                                    "verified_value": None,
                                }
                            ],
                        },
                    },
                    {
                        "review_binding": {
                            "entry_id": "entry-1",
                            "unit_id": "package-unit",
                            "payload_sha256": "b" * 64,
                            "operator_revision": 1,
                        },
                        "boundary": {"mechanical_label": "Package"},
                        "fact": {
                            "target": {
                                "target_id": "package-root",
                                "target_kind": "package",
                                "source_draft_revision": 1,
                                "identity_state": "exception",
                                "identity_candidate": None,
                                "identity_verification": "pending",
                                "identity_verification_candidate": None,
                                "classification_state": "known",
                                "classification_id": "resource.package",
                                "classification_verification": "confirmed",
                                "classification_verification_id": None,
                            },
                            "fields": [],
                        },
                    },
                ],
            }
        ]
    }


def test_stage1_item_and_package_decisions_are_separable() -> None:
    review = _stage1_projection()
    item = HARNESS.stage1_fact_decisions(review, target_kind="item")
    package = HARNESS.stage1_fact_decisions(review, target_kind="package")
    assert [row["unit_id"] for row in item] == ["item-unit"]
    assert item[0]["decision"]["identity_decision"] == {"kind": "use_research"}
    assert item[0]["decision"]["field_decisions"][0]["decision"] == {
        "kind": "use_research"
    }
    assert [row["unit_id"] for row in package] == ["package-unit"]
    assert package[0]["decision"]["identity_decision"]["kind"] == "replace"
    assert package[0]["decision"]["field_decisions"] == []


def test_stage1_forbidden_unknown_fails_closed() -> None:
    review = _stage1_projection()
    field = review["stage1_direct_reviews"][0]["units"][0]["fact"]["fields"][0]
    field.update(research_state="unknown", candidate_value=None)
    with pytest.raises(HARNESS.ContractFailure, match="no publishable value"):
        HARNESS.stage1_fact_decisions(review, target_kind="item")


def test_stage2_and_stage3_drafts_follow_candidate_contracts() -> None:
    stage2 = {
        "header": {"pending_revision": 3, "draft_revision": 0},
        "payload": {
            "kind": "stage2_information",
            "payload": {
                "pending": {
                    "pending_id": "pending-2",
                    "classification_id": "document",
                    "classification_explanation": "fixture",
                    "fields": [
                        {
                            "field_id": "summary",
                            "candidate_status": "present",
                            "candidate_values": ["summary"],
                            "verification_status": "verified",
                            "field_contract": {"unknown_policy": "forbidden"},
                        },
                        {
                            "field_id": "optional",
                            "candidate_status": "unknown",
                            "candidate_values": [],
                            "verification_status": "verified",
                            "field_contract": {"unknown_policy": "allowed"},
                        },
                    ],
                }
            },
        },
    }
    stage2_draft = HARNESS.stage2_draft_payload(stage2)
    assert [row["decision"] for row in stage2_draft["payload"]["field_decisions"]] == [
        "accept_candidate",
        "accept_unknown",
    ]

    stage3 = {
        "payload": {
            "kind": "stage3_corpus",
            "payload": {
                "pending": {
                    "pending_id": "pending-3",
                    "candidate_manifest_sha256": "c" * 64,
                },
                "candidate": {"state": "ready", "manifest_sha256": "c" * 64},
            },
        }
    }
    stage3_draft = HARNESS.stage3_draft_payload(stage3)
    assert stage3_draft["payload"]["decision"] == "publish_test_corpus"
    assert stage3_draft["payload"]["candidate_manifest_sha256"] == "c" * 64


def test_embedded_bridge_routes_match_native_contracts() -> None:
    assert HARNESS._bridge_request(
        "stage1-review-load", {"--entry-id": "entry-1", "--limit": "64"}
    ) == (
        "POST",
        "/api/agent/v1/resource/stage1/review/load",
        {"entry_id": "entry-1", "limit": 64},
    )
    assert HARNESS._bridge_request(
        "stage1-review-save", {"--request-json": '{"units":[]}'}
    )[:2] == ("POST", "/api/agent/v1/resource/stage1/review/save")
    assert HARNESS._bridge_request(
        "review-draft-save", {"--request-json": '{"kind":"stage2_information"}'}
    )[:2] == ("POST", "/api/agent/v1/resource/review/draft-save")
    stage2_start = {
        "selections": [
            {
                "entry_id": "entry-a",
                "expected_revision": 3,
                "target_item_ids": ["item-a"],
            },
            {
                "entry_id": "entry-b",
                "expected_revision": 5,
                "target_item_ids": ["item-b"],
            },
        ]
    }
    assert HARNESS._bridge_request(
        "stage2-start", {"--request-json": __import__("json").dumps(stage2_start)}
    ) == ("POST", "/api/agent/v1/resource/stage2/start", stage2_start)


def test_stage2_multi_selection_tasks_keep_item_session_identity() -> None:
    task_page = {
        "entries": [
            {
                "task_id": "stage2-session:11",
                "resource_id": 7,
                "stage": "stage2",
                "subject": {"kind": "item", "item_id": "item-a"},
                "source_kind": "stage2_session",
                "source_id": "11",
            },
            {
                "task_id": "stage2-session:12",
                "resource_id": 7,
                "stage": "stage2",
                "subject": {"kind": "item", "item_id": "item-b"},
                "source_kind": "stage2_session",
                "source_id": "12",
            },
            {
                "task_id": "stage2-session:10",
                "resource_id": 7,
                "stage": "stage2",
                "subject": {"kind": "item", "item_id": "item-a"},
                "source_kind": "stage2_session",
                "source_id": "10",
            },
        ]
    }
    matches = HARNESS.stage2_tasks_for_items(
        task_page,
        7,
        ["item-a", "item-b"],
        {"stage2-session:10"},
    )
    assert matches["item-a"]["source_id"] == "11"
    assert matches["item-b"]["source_id"] == "12"
    assert matches["item-a"]["source_id"] != matches["item-b"]["source_id"]

    with pytest.raises(HARNESS.ContractFailure, match="ambiguous"):
        HARNESS.stage2_tasks_for_items(task_page, 7, ["item-a", "item-b"])


def test_workbench_preflight_requires_exact_healthy_runtime() -> None:
    healthy = {
        "active": True,
        "pid": 101,
        "phase": "Running",
        "health": "Healthy",
        "desired": "Running",
    }
    assert HARNESS.workbench_health_state(healthy) == (True, None)
    assert HARNESS.workbench_health_state({"active": False}) == (
        False,
        "llm.workbench.runtime_unavailable",
    )
    assert HARNESS.workbench_health_state(
        {**healthy, "health": "Degraded"}
    ) == (False, "llm.workbench.runtime_unavailable")


def test_candidate_root_accepts_single_zip_wrapper_directory(tmp_path: Path) -> None:
    extracted = tmp_path / "extracted"
    candidate = extracted / "candidate"
    candidate.mkdir(parents=True)
    (candidate / "yichen-release-manifest.json").write_text("{}", encoding="utf-8")
    assert HARNESS.resolve_candidate_root(extracted) == candidate.resolve()
