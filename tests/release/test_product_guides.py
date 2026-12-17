"""Product README inputs remain buildable without engineering manuals or packaging."""
import importlib.util
import os
from pathlib import Path
import re
import shutil
import subprocess
from types import SimpleNamespace

import pytest


ROOT = Path(__file__).resolve().parents[2]


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, ROOT / "tools/release" / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


source = load("product_guide_source", "release_source_inputs.py")
review = load("product_guide_review", "prepare-private-source-snapshot.py")
GUIDES = {
    "assets/help/deps.txt": "README-DEPENDENCIES.txt",
    "assets/help/connect.txt": "README-INTERCONNECT-GUIDE.txt",
}
OLD_GUIDES = (
    "00_project_guidance/DEPENDENCY_CHECK_HANDBOOK.md",
    "00_project_guidance/YICHEN_INTERCONNECT_QUICK_START.md",
)
WAREHOUSE_REVIEW_HANDBOOKS = {
    "assets/help/beichen-capability-protocol-install.md",
    "assets/help/conversation-plugin-install.md",
}
ENGINEERING_POINTERS = {
    "00_project_guidance/handbooks/beichen_capability_protocol_install.md",
    "00_project_guidance/handbooks/conversation_plugin_install.md",
}
UNRELATED_HANDBOOK = "00_project_guidance/handbooks/component_install.md"
BUILDER = ROOT / "tools/release/build-windows-test-candidate.ps1"


@pytest.mark.parametrize("name", GUIDES)
def test_product_guides_are_real_utf8_resources_without_engineering_material(name):
    text = (ROOT / name).read_text(encoding="utf-8")
    assert text.strip()
    assert "\ufffd" not in text
    assert not re.search(r"(?i)\b[A-Z]:[\\/]", text)
    for token in ("00_project_guidance", ".validation", "artifacts/reports", "codex://",
                  "UPDATE_PLAN", "codex"):
        assert token not in text
    assert source.selected(name)
    assert name not in source.ROOT_INPUTS
    assert review.classify(name) == ("text", "source_text")


def test_real_product_resources_pass_bounded_review_while_old_manuals_stay_excluded():
    report = review.audit(ROOT, [*GUIDES, *OLD_GUIDES])
    assert {row["path"] for row in report["candidates"]} == set(GUIDES)
    assert report["counts"]["scanned_text_candidates"] == 2
    assert report["excluded_categories"] == {"engineering_or_agent_material": 2}
    assert report["source_issues"] == report["findings"] == report["manual_review"] == []
    assert report["limits"]["copied_source"] is False
    assert report["limits"]["network_accessed"] is False
    for name in OLD_GUIDES:
        assert review.classify(name) == ("excluded", "engineering_or_agent_material")
        assert not source.selected(name)


def test_generated_source_binding_uses_real_product_resources_not_old_manuals(monkeypatch):
    # Bound enumeration to these four inputs; do not rehash the whole worktree.
    names = [*GUIDES, *OLD_GUIDES]

    def git(arguments, **_):
        if arguments[-1] == "--show-toplevel":
            return SimpleNamespace(stdout=str(ROOT).encode("utf-8"))
        if arguments[-1] == "HEAD":
            return SimpleNamespace(stdout=b"a" * 40)
        assert arguments[-4:] == ["--cached", "--others", "--exclude-standard", "-z"]
        return SimpleNamespace(stdout=("\0".join(names) + "\0").encode("utf-8"))

    monkeypatch.setattr(source.subprocess, "run", git)
    binding = source.snapshot(ROOT)
    assert [row["path"] for row in binding["files"]] == sorted(GUIDES)
    assert all(row["size_bytes"] > 0 and re.fullmatch(r"[0-9a-f]{64}", row["sha256"])
               for row in binding["files"])
    assert binding["scope"] == "first_party_build_sources_and_locks"


def test_warehouse_review_embeds_and_freezes_only_the_two_exact_handbooks(tmp_path, monkeypatch):
    module = ROOT / "apps/yichen-desktop/src-tauri/src/mod_store_owned_archive.rs"
    embedded = {(module.parent / entry).resolve().relative_to(ROOT).as_posix()
                for entry in re.findall(r'include_bytes!\("([^"]+\.md)"\)', module.read_text(encoding="utf-8"))}
    assert embedded == WAREHOUSE_REVIEW_HANDBOOKS
    names = sorted(embedded | ENGINEERING_POINTERS | {UNRELATED_HANDBOOK, *OLD_GUIDES})
    for name in embedded:
        assert review.classify(name) == ("text", "source_text")
        assert "../" not in (ROOT / name).read_text(encoding="utf-8")
    for name in ENGINEERING_POINTERS:
        assert review.classify(name) == ("excluded", "engineering_or_agent_material")
    for name in names:
        path = tmp_path / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes((ROOT / name).read_bytes() if name in embedded else b"internal manual")

    def git(arguments, **_):
        if arguments[-1] == "--show-toplevel":
            return SimpleNamespace(stdout=str(tmp_path).encode("utf-8"))
        if arguments[-1] == "HEAD":
            return SimpleNamespace(stdout=b"a" * 40)
        assert arguments[-4:] == ["--cached", "--others", "--exclude-standard", "-z"]
        return SimpleNamespace(stdout=("\0".join(names) + "\0").encode("utf-8"))

    monkeypatch.setattr(source.subprocess, "run", git)
    binding = source.snapshot(tmp_path)
    assert {row["path"] for row in binding["files"]} == embedded
    assert source._exported_program_names(tmp_path) == embedded
    assert all(source.selected(name) == (name in embedded) for name in names)


def guide_copy_lines():
    text = BUILDER.read_text(encoding="utf-8")
    assert "00_project_guidance" not in text
    lines = []
    for name, output in GUIDES.items():
        windows_name = name.replace("/", "\\")
        expected = (f'Copy-Item -LiteralPath (Join-Path $projectRoot "{windows_name}") '
                    f'-Destination (Join-Path $candidateRoot "{output}") -Force')
        assert text.splitlines().count(expected) == 1
        lines.append(expected)
    return lines


def test_builder_keeps_release_readme_names_and_only_replaces_sources():
    assert len(guide_copy_lines()) == 2


@pytest.mark.skipif(os.name != "nt", reason="Windows PowerShell copy contract")
def test_actual_builder_copy_statements_preserve_release_names_and_utf8_bytes(tmp_path):
    lines = guide_copy_lines()
    command = (
        "$ErrorActionPreference='Stop'; $tokens=$null; $issues=$null; "
        "[void][System.Management.Automation.Language.Parser]::ParseFile("
        "$env:YICHEN_GUIDE_BUILDER,[ref]$tokens,[ref]$issues); "
        "if($issues.Count) { throw ($issues.Message -join '; ') }; "
        "$projectRoot=$env:YICHEN_GUIDE_ROOT; $candidateRoot=$env:YICHEN_GUIDE_OUTPUT;\n"
        + "\n".join(lines)
    )
    environment = dict(os.environ, YICHEN_GUIDE_BUILDER=str(BUILDER),
                       YICHEN_GUIDE_ROOT=str(ROOT), YICHEN_GUIDE_OUTPUT=str(tmp_path))
    result = subprocess.run([shutil.which("pwsh") or "pwsh", "-NoProfile", "-NonInteractive",
        "-Command", command], env=environment, capture_output=True, text=True,
        encoding="utf-8", errors="replace", check=False, timeout=30)
    assert result.returncode == 0, result.stdout + result.stderr
    assert {path.name for path in tmp_path.iterdir()} == set(GUIDES.values())
    for name, output in GUIDES.items():
        assert (tmp_path / output).read_bytes() == (ROOT / name).read_bytes()


def test_dependency_instructions_only_describe_the_current_check_contract():
    text = (ROOT / "assets/help/deps.txt").read_text(encoding="utf-8")
    main = (ROOT / "apps/yichen-maintenance/src/main.rs").read_text(encoding="utf-8")
    assert "check-dependencies" in main
    assert "[core_only|cpu|gpu_fp32|gpu_fp16] [--json]" in main
    for profile in ("core_only", "cpu", "gpu_fp32", "gpu_fp16"):
        assert f"check-dependencies . {profile}" in text
    for boundary in ("不联网下载", "不安装依赖", "不启动模型或数据库", "保留随包的 OCR"):
        assert boundary in text


def test_managed_instructions_name_shipped_entries_and_preserve_restart_boundaries():
    text = (ROOT / "assets/help/deps.txt").read_text(encoding="utf-8")
    for name in ("check-deps.bat", "update-deps.bat"):
        assert name not in text
    for name in ("update.bat", "repair.bat"):
        assert name in text and (ROOT / "assets/maintenance" / name).is_file()
    for boundary in ("只显示缓存", "不代表安装完成", "下次启动", "不会热切换",
                     "旧文件保留", "尚未准入", "未配置时入口会明确停止", "自建能力默认保留"):
        assert boundary in text


def test_interconnect_instructions_keep_projection_and_local_management_boundaries():
    text = (ROOT / "assets/help/connect.txt").read_text(encoding="utf-8")
    for boundary in ("个人工作区始终属于本机", "不同的设备身份和私钥", "本机文件管理或北辰治理",
                     "关闭视图只停止显示", "不停止模块、后台作业或模型任务", "不表示工作区已经断连",
                     "不用接收端自己的同名数据替代", "不通过刷新后换请求反复发送"):
        assert boundary in text

    checks = "tools/release/README-INTERCONNECT-TEST.txt"
    assert source.selected(checks)
    for guide in (text, (ROOT / checks).read_text(encoding="utf-8-sig")):
        assert "同一份 .yid 身份凭证" in guide
        assert "设备与申请" in guide
        assert "不额外等待审批" not in guide
        assert "各自独立的身份包" not in guide
