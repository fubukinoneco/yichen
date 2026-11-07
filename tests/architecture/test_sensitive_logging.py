from __future__ import annotations

import sys
from pathlib import Path


PROJECT_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(PROJECT_ROOT))

from tools.architecture.check_sensitive_logging import (  # noqa: E402
    check_sensitive_logging,
    load_config,
)


def _config() -> dict:
    return {
        "python_scan_roots": ["core"],
        "logging_call_names": ["info", "print"],
        "forbidden_identifier_fragments": ["api_key", "password"],
        "safe_identifier_suffixes": ["_present", "_redacted"],
    }


def test_current_repository_has_no_obvious_sensitive_logging() -> None:
    config = load_config(PROJECT_ROOT / "architecture" / "sensitive_data.json")
    assert all(
        (PROJECT_ROOT / scan_root).is_dir()
        for scan_root in config["python_scan_roots"]
    )
    assert check_sensitive_logging(PROJECT_ROOT, config) == []


def test_secret_identifier_in_logger_call_is_rejected(tmp_path: Path) -> None:
    source = tmp_path / "core" / "module.py"
    source.parent.mkdir(parents=True)
    source.write_text(
        "def run(logger, api_key):\n    logger.info('configured %s', api_key)\n",
        encoding="utf-8",
    )

    issues = check_sensitive_logging(tmp_path, _config())

    assert [issue.code for issue in issues] == [
        "security.sensitive_value_logged"
    ]


def test_presence_flag_is_safe(tmp_path: Path) -> None:
    source = tmp_path / "core" / "module.py"
    source.parent.mkdir(parents=True)
    source.write_text(
        "def run(logger, api_key_present):\n"
        "    logger.info('configured=%s', api_key_present)\n",
        encoding="utf-8",
    )

    assert check_sensitive_logging(tmp_path, _config()) == []
