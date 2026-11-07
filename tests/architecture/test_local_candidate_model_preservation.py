from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import uuid

import pytest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tools" / "dev" / "start-local-desktop.ps1"


def _pwsh() -> str:
    executable = shutil.which("pwsh")
    assert executable is not None
    return executable


def _fixture_root(label: str) -> Path:
    return ROOT / "build" / f".local-model-preserve-{label}-{uuid.uuid4().hex}"


def _candidate(
    root: Path,
    *,
    include_models: bool = False,
    executable_source: Path | None = None,
) -> None:
    worker_bundle = os.environ.get("YICHEN_TEST_NORMAL_FILE_WORKER_BUNDLE")
    if not worker_bundle:
        pytest.skip("Stage a normal release file-worker bundle and set YICHEN_TEST_NORMAL_FILE_WORKER_BUNDLE.")
    worker_source = Path(worker_bundle)
    assert worker_source.is_absolute() and worker_source.is_dir()
    paths = (
        "runtime/file-worker",
        "runtime/beichen-sidecar/_internal",
        "runtime/llm-workbench-sidecar/_internal",
        "runtime/ocr-runtime/python-runtime",
        "runtime/ocr-runtime/assets/fonts",
        "runtime/postgresql/bin",
    )
    for relative in paths:
        (root / relative).mkdir(parents=True, exist_ok=True)
    for name in ("yichen-file-worker.exe", "file-worker-manifest.json"):
        source = worker_source / name
        assert source.is_file() and not source.is_symlink()
        shutil.copy2(source, root / "runtime/file-worker" / name)
    for relative in (
        "runtime/beichen-sidecar/beichen-sidecar.exe",
        "runtime/llm-workbench-sidecar/llm-workbench-sidecar.exe",
        "runtime/postgresql/bin/postgres.exe",
        "runtime/beichen-sidecar-manifest.json",
        "runtime/llm-workbench-sidecar-manifest.json",
        "runtime/ocr-runtime/assets/fonts/font-manifest.json",
    ):
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(b"fixture")
    executable = root / "yichen.exe"
    if executable_source is None:
        executable.write_bytes(b"fixture")
    else:
        shutil.copy2(executable_source, executable)
    (root / "yichen-release-manifest.json").write_text(
        json.dumps(
            {
                "schema_version": 1,
                "model_assets": "not-staged",
                "temporary_auth_bypass_capable": False,
            }
        ),
        encoding="utf-8",
    )
    if include_models:
        (root / "runtime/model-assets/models").mkdir(parents=True)
        (root / "runtime/model-assets/models/injected.bin").write_bytes(b"candidate")


def _run(candidate: Path, local: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            _pwsh(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(SCRIPT),
            "-InstallCandidateRoot",
            str(candidate),
            "-LocalRoot",
            str(local),
            "-SkipExecutableValidation",
            "-NoLaunch",
        ],
        cwd=ROOT,
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def _run_startup_diagnostic(
    candidate: Path, local: Path, diagnostic: Path
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            _pwsh(),
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(SCRIPT),
            "-InstallCandidateRoot",
            str(candidate),
            "-LocalRoot",
            str(local),
            "-SkipExecutableValidation",
            "-StartupDiagnostics",
            "-StartupDiagnosticPath",
            str(diagnostic),
        ],
        cwd=ROOT,
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )


def test_test_candidate_install_preserves_only_existing_models() -> None:
    candidate = _fixture_root("candidate")
    local = _fixture_root("local")
    try:
        _candidate(candidate)
        models = local / "runtime/model-assets/models"
        models.mkdir(parents=True)
        (models / "sentinel.bin").write_bytes(b"old-model")
        (local / "runtime/ocr-runtime/python-runtime/old.bin").parent.mkdir(
            parents=True
        )
        (local / "runtime/ocr-runtime/python-runtime/old.bin").write_bytes(b"old-runtime")

        result = _run(candidate, local)

        assert result.returncode == 0, result.stderr
        assert (local / "runtime/model-assets/models/sentinel.bin").read_bytes() == b"old-model"
        assert not (local / "runtime/ocr-runtime/python-runtime/old.bin").exists()
        assert not list(local.glob(".yichen-model-preserve-*"))
    finally:
        shutil.rmtree(candidate, ignore_errors=True)
        shutil.rmtree(local, ignore_errors=True)


def test_not_staged_candidate_containing_models_is_rejected_before_preservation() -> None:
    candidate = _fixture_root("candidate-invalid")
    local = _fixture_root("local-invalid")
    try:
        _candidate(candidate, include_models=True)
        models = local / "runtime/model-assets/models"
        models.mkdir(parents=True)
        sentinel = models / "sentinel.bin"
        sentinel.write_bytes(b"old-model")

        result = _run(candidate, local)

        assert result.returncode != 0
        assert "must not contain model assets" in result.stderr
        assert sentinel.read_bytes() == b"old-model"
    finally:
        shutil.rmtree(candidate, ignore_errors=True)
        shutil.rmtree(local, ignore_errors=True)


@pytest.mark.skipif(os.name != "nt", reason="Windows executable launch semantics")
def test_startup_diagnostic_records_bounded_early_exit_without_raw_output() -> None:
    candidate = _fixture_root("candidate-startup-diagnostic")
    local = _fixture_root("local-startup-diagnostic")
    diagnostic = (
        ROOT
        / "artifacts"
        / "test_runs"
        / f"startup-diagnostic-test-{uuid.uuid4().hex}.json"
    )
    harmless_executable = shutil.which("where.exe")
    assert harmless_executable is not None
    try:
        _candidate(candidate, executable_source=Path(harmless_executable))

        result = _run_startup_diagnostic(candidate, local, diagnostic)

        assert result.returncode == 0, result.stderr
        record = json.loads(diagnostic.read_text(encoding="utf-8-sig"))
        assert record == {
            "schema_version": 1,
            "observation_seconds": 10,
            "process_id": record["process_id"],
            "state": "exited_early",
            "exit_code": record["exit_code"],
            "failure_codes": [
                "desktop.launch.process_exited_early",
                "desktop.launch.early_exit_nonzero",
            ],
            "startup_failure": {
                "state": "not_applicable",
                "failure_code": None,
                "cause_code": None,
            },
        }
        assert isinstance(record["process_id"], int) and record["process_id"] > 0
        assert isinstance(record["exit_code"], int) and record["exit_code"] != 0
        assert not list(diagnostic.parent.glob(".startup-diagnostic-*.json"))
    finally:
        diagnostic.unlink(missing_ok=True)
        shutil.rmtree(candidate, ignore_errors=True)
        shutil.rmtree(local, ignore_errors=True)


def test_startup_diagnostic_rejects_output_outside_test_and_artifact_roots() -> None:
    candidate = _fixture_root("candidate-startup-path")
    local = _fixture_root("local-startup-path")
    outside = ROOT / f"startup-diagnostic-{uuid.uuid4().hex}.json"
    try:
        result = _run_startup_diagnostic(candidate, local, outside)

        assert result.returncode != 0
        assert "exact local root or project artifacts directory" in result.stderr
        assert not outside.exists()
        assert not local.exists()
    finally:
        outside.unlink(missing_ok=True)
        shutil.rmtree(candidate, ignore_errors=True)
        shutil.rmtree(local, ignore_errors=True)


def _receipt_projection(root: Path, *, exit_code: int = 78) -> dict:
    command = """
$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($env:YICHEN_TEST_SCRIPT, [ref]$tokens, [ref]$errors)
if ($errors.Count -ne 0) { throw 'Launcher parse failed.' }
$functions = $ast.FindAll({ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
    $node.Name -in @('Resolve-StartupFailureReceipt', 'Read-StartupFailureReceipt')
}, $true)
foreach ($function in $functions) { Invoke-Expression $function.Extent.Text }
Read-StartupFailureReceipt -CandidateRoot $env:YICHEN_TEST_ROOT -ProcessId 12345 -ExitCode ([int]$env:YICHEN_TEST_EXIT) | ConvertTo-Json -Compress
"""
    result = subprocess.run(
        [_pwsh(), "-NoProfile", "-Command", command],
        cwd=ROOT,
        env={
            **os.environ,
            "YICHEN_TEST_SCRIPT": str(SCRIPT),
            "YICHEN_TEST_ROOT": str(root),
            "YICHEN_TEST_EXIT": str(exit_code),
        },
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


@pytest.mark.parametrize(
    "override",
    [
        None,
        {"schema_version": 2},
        {"schema_version": "1"},
        {"process_id": 54321},
        {"process_id": "12345"},
        {"exit_code": 0},
        {"failure_code": "desktop.startup.invented"},
        {"cause_code": "secret/path value"},
        {"cause_code": "x" * 129},
        {"unexpected_body": "must_not_project"},
    ],
)
def test_startup_failure_receipt_validates_scope_and_safe_projection(override: dict | None) -> None:
    root = _fixture_root("receipt-validation")
    root.mkdir(parents=True)
    receipt = {
        "schema_version": 1,
        "process_id": 12345,
        "exit_code": 78,
        "failure_code": "desktop.startup.temporary_auth_bypass_failed",
        "cause_code": "identity.temporary_auth_unavailable",
    }
    if override:
        receipt.update(override)
    try:
        (root / "startup-failure-v1.json").write_text(json.dumps(receipt), encoding="utf-8")
        projection = _receipt_projection(root)
        assert projection == {
            "state": "verified" if override is None else "unavailable",
            "failure_code": receipt["failure_code"] if override is None else None,
            "cause_code": receipt["cause_code"] if override is None else None,
        }
    finally:
        shutil.rmtree(root, ignore_errors=True)


@pytest.mark.parametrize("body", [None, "not-json", "x" * 4097])
def test_startup_failure_receipt_missing_malformed_or_oversized_is_unavailable(body: str | None) -> None:
    root = _fixture_root("receipt-unavailable")
    root.mkdir(parents=True)
    try:
        if body is not None:
            (root / "startup-failure-v1.json").write_text(body, encoding="utf-8")
        assert _receipt_projection(root) == {
            "state": "unavailable", "failure_code": None, "cause_code": None,
        }
    finally:
        shutil.rmtree(root, ignore_errors=True)


@pytest.mark.skipif(os.name != "nt", reason="Windows executable launch semantics")
def test_startup_diagnostic_merges_exact_child_receipt_and_removes_stale_receipt() -> None:
    rustc = shutil.which("rustc")
    assert rustc is not None
    candidate = _fixture_root("candidate-receipt")
    local = _fixture_root("local-receipt")
    diagnostic = ROOT / "artifacts/test_runs" / f"startup-receipt-test-{uuid.uuid4().hex}.json"
    try:
        _candidate(candidate)
        source = candidate / "fixture.rs"
        source.write_text(r'''
fn main() {
    let path = std::env::current_exe().unwrap().parent().unwrap().join("startup-failure-v1.json");
    if path.exists() || std::env::var("YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS").as_deref() != Ok("1") {
        std::process::exit(79);
    }
    let receipt = format!(r#"{{"schema_version":1,"process_id":{},"exit_code":78,"failure_code":"desktop.startup.webview2_unavailable","cause_code":null}}"#, std::process::id());
    std::fs::write(path, receipt).unwrap();
    std::process::exit(78);
}
''', encoding="utf-8")
        compiled = subprocess.run(
            [rustc, str(source), "-o", str(candidate / "yichen.exe")],
            check=False, capture_output=True, text=True, encoding="utf-8", errors="replace",
        )
        assert compiled.returncode == 0, compiled.stderr
        local.mkdir(parents=True)
        (local / "startup-failure-v1.json").write_text('{"old":true}', encoding="utf-8")
        result = _run_startup_diagnostic(candidate, local, diagnostic)
        assert result.returncode == 0, result.stderr
        record = json.loads(diagnostic.read_text(encoding="utf-8-sig"))
        assert record["exit_code"] == 78
        assert record["startup_failure"] == {
            "state": "verified",
            "failure_code": "desktop.startup.webview2_unavailable",
            "cause_code": None,
        }
        child = json.loads((local / "startup-failure-v1.json").read_text(encoding="utf-8"))
        assert child["process_id"] == record["process_id"]
    finally:
        diagnostic.unlink(missing_ok=True)
        shutil.rmtree(candidate, ignore_errors=True)
        shutil.rmtree(local, ignore_errors=True)


@pytest.mark.skipif(os.name != "nt", reason="Windows junction semantics")
def test_startup_failure_receipt_rejects_linked_ancestor() -> None:
    root = _fixture_root("receipt-linked-ancestor")
    target = root / "actual"
    child = target / "child"
    link = root / "linked"
    child.mkdir(parents=True)
    receipt = {
        "schema_version": 1, "process_id": 12345, "exit_code": 78,
        "failure_code": "desktop.startup.webview2_unavailable", "cause_code": None,
    }
    receipt_path = child / "startup-failure-v1.json"
    receipt_path.write_text(json.dumps(receipt), encoding="utf-8")
    try:
        created = subprocess.run(
            [_pwsh(), "-NoProfile", "-Command",
             "New-Item -ItemType Junction -Path $env:YICHEN_TEST_LINK -Target $env:YICHEN_TEST_TARGET -ErrorAction Stop | Out-Null"],
            env={**os.environ, "YICHEN_TEST_LINK": str(link), "YICHEN_TEST_TARGET": str(target)},
            check=False, capture_output=True, text=True, encoding="utf-8", errors="replace",
        )
        if created.returncode != 0:
            pytest.skip("Host does not permit the isolated junction fixture.")
        assert _receipt_projection(link / "child") == {
            "state": "unavailable", "failure_code": None, "cause_code": None,
        }
        assert json.loads(receipt_path.read_text(encoding="utf-8")) == receipt
    finally:
        if link.exists():
            assert link.resolve().is_relative_to((ROOT / "build").resolve())
            os.rmdir(link)
        assert root.resolve().is_relative_to((ROOT / "build").resolve())
        shutil.rmtree(root, ignore_errors=True)


def test_credential_cleanup_does_not_inherit_startup_diagnostics() -> None:
    command = """
$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($env:YICHEN_TEST_SCRIPT, [ref]$tokens, [ref]$errors)
if ($errors.Count -ne 0) { throw 'Launcher parse failed.' }
$definition = $ast.Find({ param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and
    $node.Name -eq 'Invoke-TemporaryAuthCredentialCleanup'
}, $true)
Invoke-Expression $definition.Extent.Text
$localExecutable = 'fixture-not-executed'
$IsolatedRuntimeState = $false
$global:observed = 0
function Start-Process {
    param($FilePath, [switch]$Wait, [switch]$PassThru)
    if ($null -ne $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS) { throw 'Inherited diagnostic opt-in.' }
    $global:observed++
    return [pscustomobject]@{ ExitCode = 0 }
}
$env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS = '1'
Invoke-TemporaryAuthCredentialCleanup
if ($global:observed -ne 1 -or $env:YICHEN_LOCAL_TEST_STARTUP_DIAGNOSTICS -ne '1') { throw 'Environment was not restored.' }
"""
    result = subprocess.run(
        [_pwsh(), "-NoProfile", "-Command", command],
        env={**os.environ, "YICHEN_TEST_SCRIPT": str(SCRIPT)},
        check=False, capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    assert result.returncode == 0, result.stderr


@pytest.mark.skipif(os.name != "nt", reason="Windows junction semantics")
def test_nested_model_link_is_rejected_without_moving_the_model_tree() -> None:
    candidate = _fixture_root("candidate-link")
    local = _fixture_root("local-link")
    outside = _fixture_root("outside-link")
    try:
        _candidate(candidate)
        models = local / "runtime/model-assets/models"
        models.mkdir(parents=True)
        outside.mkdir(parents=True)
        (outside / "sentinel.bin").write_bytes(b"outside")
        junction = models / "linked"
        command = subprocess.run(
            ["cmd", "/c", "mklink", "/J", str(junction), str(outside)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        if command.returncode != 0:
            pytest.skip(command.stderr)

        result = _run(candidate, local)

        assert result.returncode != 0
        assert "linked local model entry" in result.stderr
        assert junction.exists()
        assert (outside / "sentinel.bin").read_bytes() == b"outside"
    finally:
        junction = local / "runtime/model-assets/models/linked"
        if junction.exists():
            os.rmdir(junction)
        shutil.rmtree(candidate, ignore_errors=True)
        shutil.rmtree(local, ignore_errors=True)
        shutil.rmtree(outside, ignore_errors=True)
