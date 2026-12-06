from __future__ import annotations

import json
import sys
from pathlib import Path

import pytest

PROJECT_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(PROJECT_ROOT))

from tools.architecture.check_boundaries import (  # noqa: E402
    check_repository,
    load_config,
)


def _write_config(root: Path, value: dict) -> dict:
    path = root / "architecture" / "boundaries.json"
    path.parent.mkdir(parents=True)
    path.write_text(json.dumps(value), encoding="utf-8")
    return value


def _minimal_config() -> dict:
    return {
        "schema_version": 1,
        "python_owners": {
            "core.llm_core": {"allowed_core_dependencies": []},
            "core.automation": {"allowed_core_dependencies": ["core.llm_core"]},
            "core.beichen_hub": {
                "allowed_core_dependencies": ["core.llm_core"]
            },
        },
        "forbidden_imports_by_owner": {},
        "dynamic_import_allowlist": {},
        "cross_owner_import_allowlist": [],
        "private_import_allowlist": [],
        "native_frontend_application_attributes": {},
    }


def test_current_repository_satisfies_frozen_boundaries() -> None:
    config = load_config(PROJECT_ROOT / "architecture" / "boundaries.json")
    assert check_repository(PROJECT_ROOT, config) == []


def test_retired_sequence_runtime_cannot_restore_in_process_code_loading(tmp_path: Path) -> None:
    target = tmp_path / "core/beichen_hub/sequence_protocol/runtime.py"
    target.parent.mkdir(parents=True)
    target.write_text("import importlib\nimportlib.import_module('owned_candidate')\n", encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture/boundaries.json")

    assert [issue.code for issue in check_repository(tmp_path, config)] == [
        "architecture.dynamic_code_loading"
    ]


@pytest.mark.parametrize("relative,calls", [
    ("core/beichen_hub/sequence_protocol/managed_script_worker.py", ["importlib.import_module", "exec"]),
    ("core/beichen_hub/sequence_protocol/managed_mcp_server_worker.py", ["importlib.import_module"]),
    ("core/beichen_hub/sovits_importer_worker.py", [
        "importlib.util.module_from_spec", "importlib.util.spec_from_file_location", "spec.loader.exec_module",
    ]),
    ("core/llm_core/local_deploy/sovits_worker.py", [
        "importlib.import_module", "importlib.util.module_from_spec", "importlib.util.spec_from_file_location", "spec.loader.exec_module", "exec",
    ]),
])
def test_reviewed_worker_loaders_allow_only_exact_files_and_calls(tmp_path: Path, relative: str, calls: list[str]) -> None:
    target = tmp_path / relative
    target.parent.mkdir(parents=True)
    source = "import importlib\n" + "\n".join(f"{call}('owned_candidate')" for call in calls) + "\n"
    target.write_text(source, encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture/boundaries.json")
    assert set(config["dynamic_import_allowlist"][relative]) == set(calls)
    assert check_repository(tmp_path, config) == []

    target.write_text(source + "eval('owned_candidate')\n", encoding="utf-8")
    assert [issue.code for issue in check_repository(tmp_path, config)] == [
        "architecture.dynamic_code_loading"
    ]
    target.write_text(source, encoding="utf-8")
    sibling = target.with_name(target.stem + "_other.py")
    sibling.write_text(source, encoding="utf-8")
    issues = check_repository(tmp_path, config)
    assert len(issues) == len(calls)
    assert all(issue.code == "architecture.dynamic_code_loading" for issue in issues)
    assert all(issue.file.endswith("_other.py") for issue in issues)


def test_mcp_private_imports_are_limited_to_two_pinned_shim_symbols(tmp_path: Path) -> None:
    target = tmp_path / "core/beichen_hub/sequence_protocol/managed_mcp_transport.py"
    target.parent.mkdir(parents=True)
    source = "from mcp.client.stdio import _create_platform_compatible_process, _stop_server_process\n"
    target.write_text(source, encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture/boundaries.json")
    assert check_repository(tmp_path, config) == []

    target.write_text(source + "from mcp.client.stdio import _unreviewed_internal\n", encoding="utf-8")
    assert [issue.code for issue in check_repository(tmp_path, config)] == [
        "architecture.private_import"
    ]
    target.write_text(source, encoding="utf-8")
    target.with_name("another_transport.py").write_text(source, encoding="utf-8")
    assert [issue.code for issue in check_repository(tmp_path, config)] == [
        "architecture.private_import", "architecture.private_import"
    ]


@pytest.mark.parametrize("attribute", [
    "activate_chat_route", "sequence_interface_manager", "set_free_plan_request_policy",
])
def test_retired_native_frontend_access_is_not_reauthorized(tmp_path: Path, attribute: str) -> None:
    target = tmp_path / "core/beichen_hub/native_frontend.py"
    target.parent.mkdir(parents=True)
    target.write_text(f"class Frontend:\n    def action(self):\n        return self.application.{attribute}\n", encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture/boundaries.json")
    assert [issue.code for issue in check_repository(tmp_path, config)] == [
        "architecture.frontend_internal_access"
    ]


def test_reverse_core_dependency_is_rejected(tmp_path: Path) -> None:
    target = tmp_path / "core" / "llm_core" / "bad.py"
    target.parent.mkdir(parents=True)
    target.write_text("from core.beichen_hub import BeichenApplication\n", encoding="utf-8")
    config = _write_config(tmp_path, _minimal_config())

    issues = check_repository(tmp_path, config)

    assert [issue.code for issue in issues] == [
        "architecture.cross_owner_import"
    ]


@pytest.mark.parametrize("target_owner", ["core.beichen_hub", "core.llm_core"])
def test_workbench_cannot_import_beichen_sidecar(
    tmp_path: Path, target_owner: str
) -> None:
    target = tmp_path / "core" / "yichen_llm_workbench" / "bad.py"
    target.parent.mkdir(parents=True)
    target.write_text(f"import {target_owner}\n", encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture" / "boundaries.json")

    issues = check_repository(tmp_path, config)

    assert [issue.code for issue in issues] == [
        "architecture.cross_owner_import"
    ]


@pytest.mark.parametrize("source_owner", ["beichen_hub", "llm_core", "automation"])
def test_other_owners_cannot_import_workbench_internals(
    tmp_path: Path, source_owner: str
) -> None:
    target = tmp_path / "core" / source_owner / "bad.py"
    target.parent.mkdir(parents=True)
    target.write_text("import core.yichen_llm_workbench.host\n", encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture" / "boundaries.json")

    issues = check_repository(tmp_path, config)

    assert [issue.code for issue in issues] == [
        "architecture.cross_owner_import"
    ]


def test_workbench_public_import_within_owner_remains_allowed(tmp_path: Path) -> None:
    target = tmp_path / "core" / "yichen_llm_workbench" / "valid.py"
    target.parent.mkdir(parents=True)
    target.write_text("import core.yichen_llm_workbench.contracts\n", encoding="utf-8")
    config = load_config(PROJECT_ROOT / "architecture" / "boundaries.json")

    assert check_repository(tmp_path, config) == []


def test_private_import_within_same_owner_is_allowed(tmp_path: Path) -> None:
    package = tmp_path / "core" / "beichen_hub"
    package.mkdir(parents=True)
    (package / "caller.py").write_text(
        "from .implementation import _internal_helper\n", encoding="utf-8"
    )
    (package / "implementation.py").write_text(
        "def _internal_helper():\n    return None\n", encoding="utf-8"
    )

    assert check_repository(tmp_path, _minimal_config()) == []


def test_relative_cross_owner_private_import_is_rejected(tmp_path: Path) -> None:
    target = tmp_path / "core" / "beichen_hub" / "pkg" / "consumer.py"
    target.parent.mkdir(parents=True)
    target.write_text(
        "from ...yichen_llm_workbench.host import _private_helper\n",
        encoding="utf-8",
    )
    config = _minimal_config()
    config["python_owners"]["core.yichen_llm_workbench"] = {
        "allowed_core_dependencies": []
    }

    issues = check_repository(tmp_path, config)

    assert {issue.code for issue in issues} == {
        "architecture.cross_owner_import",
        "architecture.private_import",
    }


def test_private_alias_cannot_borrow_another_alias_owner(tmp_path: Path) -> None:
    target = tmp_path / "core" / "beichen_hub" / "consumer.py"
    target.parent.mkdir(parents=True)
    target.write_text(
        "from core import llm_core, _unknown_private\n",
        encoding="utf-8",
    )

    issues = check_repository(tmp_path, _minimal_config())

    assert [issue.code for issue in issues] == ["architecture.private_import"]


def test_parent_package_import_resolves_foreign_owner_dependency(tmp_path: Path) -> None:
    target = tmp_path / "core" / "beichen_hub" / "consumer.py"
    target.parent.mkdir(parents=True)
    target.write_text("from core import llm_core\n", encoding="utf-8")
    config = _minimal_config()
    config["python_owners"]["core.beichen_hub"]["allowed_core_dependencies"] = []

    issues = check_repository(tmp_path, config)

    assert [issue.code for issue in issues] == ["architecture.cross_owner_import"]


def test_public_cross_owner_import_requires_exact_file_and_module_allowlist(
    tmp_path: Path,
) -> None:
    application = tmp_path / "core" / "beichen_hub" / "application.py"
    application.parent.mkdir(parents=True)
    application.write_text(
        "from core.automation.free_plan_script_port import FreePlanScriptPort\n",
        encoding="utf-8",
    )
    config = _minimal_config()
    config["cross_owner_import_allowlist"] = [
        {
            "file": "core/beichen_hub/application.py",
            "module": "core.automation.free_plan_script_port",
        }
    ]

    assert check_repository(tmp_path, config) == []

    application.write_text(
        "from core.automation.free_plan_script_port import FreePlanScriptPort\n"
        "from core.automation.other import Secret\n",
        encoding="utf-8",
    )
    issues = check_repository(tmp_path, config)
    assert [(issue.code, issue.file, issue.line) for issue in issues] == [
        ("architecture.cross_owner_import", "core/beichen_hub/application.py", 2)
    ]

    other = tmp_path / "core" / "beichen_hub" / "other.py"
    other.write_text(
        "from core.automation.free_plan_script_port import FreePlanScriptPort\n",
        encoding="utf-8",
    )
    issues = check_repository(tmp_path, config)

    assert [(issue.code, issue.file, issue.line) for issue in issues] == [
        ("architecture.cross_owner_import", "core/beichen_hub/application.py", 2),
        ("architecture.cross_owner_import", "core/beichen_hub/other.py", 1),
    ]


def test_unregistered_dynamic_loader_is_rejected(tmp_path: Path) -> None:
    target = tmp_path / "core" / "beichen_hub" / "bad.py"
    target.parent.mkdir(parents=True)
    target.write_text(
        "import importlib\nimportlib.import_module('arbitrary.plugin')\n",
        encoding="utf-8",
    )
    config = _write_config(tmp_path, _minimal_config())

    issues = check_repository(tmp_path, config)

    assert [issue.code for issue in issues] == [
        "architecture.dynamic_code_loading"
    ]


def test_new_frontend_application_access_is_rejected(tmp_path: Path) -> None:
    target = tmp_path / "core" / "beichen_hub" / "native_frontend.py"
    target.parent.mkdir(parents=True)
    target.write_text(
        "def read(self):\n    return self.application.new_internal_service\n",
        encoding="utf-8",
    )
    config = _minimal_config()
    config["native_frontend_application_attributes"] = {
        "file": "core/beichen_hub/native_frontend.py",
        "allowed": [],
    }
    _write_config(tmp_path, config)

    issues = check_repository(tmp_path, config)

    assert [issue.code for issue in issues] == [
        "architecture.frontend_internal_access"
    ]
