from __future__ import annotations

import json
import re
import tomllib
from fnmatch import fnmatchcase
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]
GUIDANCE = ROOT / "00_project_guidance"

LINK = re.compile(r"\[[^\]]+\]\(([^)]+)\)")
BATCH_ID = re.compile(r"\bB\d{3}[a-z]?\b")
DATED_HISTORICAL_DOCUMENT = re.compile(r"_20\d{6}\.md$")


def _documents() -> list[Path]:
    return [ROOT / "README.md", *sorted(GUIDANCE.rglob("*.md"))]


def _is_dated_historical_document(path: Path) -> bool:
    return DATED_HISTORICAL_DOCUMENT.search(path.name) is not None


def _local_link_targets(path: Path) -> set[Path]:
    targets: set[Path] = set()
    for raw_target in LINK.findall(path.read_text(encoding="utf-8")):
        target = raw_target.strip().strip("<>")
        if (
            not target
            or target.startswith("#")
            or "://" in target
            or target.startswith("mailto:")
        ):
            continue
        relative = target.split("#", 1)[0]
        if relative:
            targets.add((path.parent / relative).resolve())
    return targets


def test_authoritative_document_set_is_current_and_complete() -> None:
    required = {
        "README.md",
        "GLOSSARY.md",
        "YICHEN_V0_1_DESIGN_MANUAL.md",
        "ARCHITECTURE.md",
        "INTERFACES.md",
        "SECURITY_AND_PRIVACY.md",
        "PROJECT_STRUCTURE.md",
        "BUILD_TEST_RELEASE.md",
        "PACKAGING_HANDBOOK.md",
        "WINDOWS_DEPLOYMENT_RUNBOOK.md",
        "COMPONENT_AUTHORING_HANDBOOK.md",
        "RESOURCE_INDEX_PIPELINE_HANDBOOK.md",
        "LLM_WORKBENCH_STANDARD_INTEGRATION_HANDBOOK.md",
        "BEICHEN_WORKBENCH_V2_INTEGRATION.md",
        "MODULE_TOOL_PACKAGE_AUTHORING_HANDBOOK.md",
        "XINGSHI_RECOVERY_HANDBOOK.md",
        "PROJECT_OWN_TERMS_INDEX_20260808.md",
    }

    assert required <= {path.name for path in GUIDANCE.iterdir() if path.is_file()}
    assert not list((GUIDANCE / "reports").rglob("*.md"))
    assert not [
        path
        for pattern in ("*RELEASE_NOTES*.md", "*REVIEW_MARKS*.md", "*_PLAN*.md")
        for path in GUIDANCE.rglob(pattern)
        if fnmatchcase(path.name, pattern) and not _is_dated_historical_document(path)
    ]
    assert not [
        path for path in (GUIDANCE / "engineering_records").rglob("*") if path.is_file()
    ]
    assert not [
        path for path in (GUIDANCE / "connector_packages").rglob("*") if path.is_file()
    ]
    assert not (ROOT / "run_beichen_frontend.py").exists()


def test_handbook_indexes_cover_the_current_document_set() -> None:
    handbook_index = GUIDANCE / "README.md"
    indexed = _local_link_targets(handbook_index)
    expected = {
        path.resolve()
        for directory in (GUIDANCE, GUIDANCE / "modules")
        for path in directory.glob("*.md")
        if path != handbook_index and not _is_dated_historical_document(path)
    }
    assert expected - indexed == set()

    adr_directory = GUIDANCE / "architecture_decisions"
    adr_index = adr_directory / "README.md"
    indexed_adrs = _local_link_targets(adr_index)
    expected_adrs = {
        path.resolve()
        for path in adr_directory.glob("*.md")
        if path != adr_index
    }
    assert expected_adrs - indexed_adrs == set()


def test_component_validation_status_references_current_evidence() -> None:
    status_path = GUIDANCE / "reports" / "COMPONENT_VALIDATION_STATUS.json"
    status = json.loads(status_path.read_text(encoding="utf-8"))

    assert status["ordered_gates"] == ["V1", "V2", "V3"]
    for gate_id in status["ordered_gates"]:
        gate = status["gates"][gate_id]
        assert gate["status"] == "passed"
        assert gate["evidence"]
        for evidence in gate["evidence"]:
            assert (ROOT / evidence).exists(), f"{gate_id} -> {evidence}"


def test_documents_have_no_batch_governance_or_personal_samples() -> None:
    for path in _documents():
        content = path.read_text(encoding="utf-8")
        assert not BATCH_ID.search(content), path
        assert "QQ_EXCHANGE_SAMPLES" not in content, path
        if path.name not in {"BEICHEN_FINAL_ACCEPTANCE_REGISTER.md"}:
            assert "I:\\yichen" not in content, path
            assert "C:\\Users\\" not in content, path


def test_local_markdown_links_resolve() -> None:
    missing: list[str] = []
    for path in _documents():
        content = path.read_text(encoding="utf-8")
        for raw_target in LINK.findall(content):
            target = raw_target.strip().strip("<>")
            if (
                not target
                or target.startswith("#")
                or "://" in target
                or target.startswith("mailto:")
            ):
                continue
            relative = target.split("#", 1)[0]
            if relative and not (path.parent / relative).resolve().exists():
                missing.append(f"{path.relative_to(ROOT)} -> {relative}")

    assert missing == []


def test_public_names_and_release_version_are_consistent() -> None:
    corpus = "\n".join(path.read_text(encoding="utf-8") for path in _documents())

    for public_name in (
        "易辰系统",
        "易辰框架",
        "北辰中枢",
        "星核熔炉",
        "序轨协议",
        "星识云图",
        "资源管理器",
        "模组商店",
    ):
        assert public_name in corpus

    root_package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    desktop_package = json.loads(
        (ROOT / "apps/yichen-desktop-ui/package.json").read_text(encoding="utf-8")
    )
    tauri_config = json.loads(
        (ROOT / "apps/yichen-desktop/src-tauri/tauri.conf.json").read_text(
            encoding="utf-8"
        )
    )
    rust_workspace = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    python_project = tomllib.loads(
        (ROOT / "pyproject.toml").read_text(encoding="utf-8")
    )
    release_versions = {
        "npm workspace": root_package["version"],
        "desktop UI": desktop_package["version"],
        "Tauri product": tauri_config["version"],
        "Rust workspace": rust_workspace["workspace"]["package"]["version"],
        "Python project": python_project["project"]["version"],
    }
    release_version = root_package["version"]
    assert re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?", release_version)
    assert release_versions == {name: release_version for name in release_versions}
    assert tauri_config["productName"] == "易辰"
    assert tauri_config["app"]["windows"][0]["title"] == "易辰"

    public_readme = (ROOT / "README.md").read_text(encoding="utf-8")
    assert f"`{release_version}`" in public_readme
    assert "docs/public/install.md" in public_readme
    install_guide = (ROOT / "docs/public/install.md").read_text(encoding="utf-8")
    # The workspace version is not necessarily a downloadable GitHub Release.
    if release_version not in {"0.2.5", "0.2.6"}:
        release_url = f"https://github.com/fubukinoneco/yichen/releases/tag/v{release_version}"
        assert release_url in public_readme and release_url in install_guide
        assert f"YiChen-{release_version}-Setup.exe" in install_guide
    assert "`program.zip`" in install_guide and "`.001`" in install_guide
    assert "`payload`" in install_guide
    assert "补全依赖" in install_guide and "update.bat" in install_guide
    assert re.search(r"正常[^\n]{0,40}身份", public_readme)
    assert re.search(r"发行包不(?:包)?含[^\n]{0,100}个人数据", public_readme)
    assert "Data" in public_readme


def test_windows_local_transition_does_not_advertise_withdrawn_media() -> None:
    policy = json.loads((ROOT / "architecture/windows_local_setup_0_2_6.json").read_text(encoding="utf-8"))
    assert [row["version"] for row in policy["predecessors"]] == ["0.2.4", "0.2.5"]
    version = policy["target_version"]
    readme = (ROOT / "README.md").read_text(encoding="utf-8")
    guide = (ROOT / "docs/public/install.md").read_text(encoding="utf-8")
    for document in (readme, guide, (ROOT / "docs/public/build-from-source.md").read_text(encoding="utf-8")):
        assert "0.2.5" in document and "撤下" in document
        assert not re.search(r"/releases/(?:tag|download)/v0\.2\.[56](?:\b|/)", document)
    assert "/tree/v0.2.5" in readme and "/releases/tag/v0.2.4" in guide
    assert f"YiChen-{version}-Setup.exe" in guide and "完整本地包" in guide
    for instruction in ("更新已有安装", "恢复中断更新", "修复此版本", "旧版无法读取新格式"):
        assert instruction in guide
