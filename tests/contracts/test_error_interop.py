from __future__ import annotations

import json
import re
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
EXPECTED_CATEGORIES = {
    "validation",
    "authentication",
    "authorization",
    "not_found",
    "conflict",
    "rate_limited",
    "temporarily_unavailable",
    "dependency_unavailable",
    "integrity",
    "internal",
}


def test_python_can_distinguish_every_public_error_category() -> None:
    errors = json.loads(
        (ROOT / "tests/contracts/error_categories.json").read_text(encoding="utf-8")
    )

    assert {error["category"] for error in errors} == EXPECTED_CATEGORIES
    for error in errors:
        assert error["message_key"] == f"error.{error['code']}"
        assert re.fullmatch(r"[0-9a-f]{32}", error["trace_id"])
        assert error["trace_id"] != "0" * 32
        assert error["retryability"] in {
            "never",
            "manual",
            "automatic",
            "after_condition",
        }
