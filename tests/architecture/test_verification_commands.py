from __future__ import annotations

import json
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def test_package_exposes_one_full_verification_entrypoint() -> None:
    package = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    scripts = package["scripts"]

    assert scripts["verify:rust"] == "node tools/verify/run.mjs rust"
    assert scripts["verify:frontend"] == "node tools/verify/run.mjs frontend"
    assert scripts["verify:architecture"] == "node tools/verify/run.mjs architecture"
    assert scripts["verify:python"] == "node tools/verify/run.mjs python"
    assert scripts["verify"] == "node tools/verify/run.mjs all"
    assert scripts["verify:clean"] == "node tools/verify/clean-build.mjs"


def test_verification_runner_locks_dependencies_and_confines_pytest_cleanup() -> None:
    source = (ROOT / "tools/verify/run.mjs").read_text(encoding="utf-8")
    # Detailed deletion behavior is covered by the Node behavioral tests.
    assert '"tools/verify/temp-root-cleanup.test.mjs"' in source
    assert source.count('"--locked"') >= 3
    assert "process.env.YICHEN_HOST_FIXTURE_TEMP" in source
    assert "assertTempParentOutsideProject(allowedRoot, await realpath(root))" in source
    assert "resolve(tmpdir()" not in source
    assert "resolve(allowedRoot, randomUUID())" in source
    assert '"no:cacheprovider"' in source
    assert "TEMP: tempRoot" in source
    assert "TMP: tempRoot" in source
    assert "assertVerifiedTempRoot(tempRoot, allowedRoot)" in source
    assert "runWithCleanupPreservingFailure(" in source
    assert "() => removeVerifiedTempRoot(tempRoot, allowedRoot)" in source
    for checker in (
        "check_rust_dependencies.py",
        "check_core_module_boundaries.py",
        "check_release_schema_matrix.py",
    ):
        assert checker in source


def test_clean_build_only_removes_generated_roots_before_rebuilding() -> None:
    source = (ROOT / "tools/verify/clean-build.mjs").read_text(encoding="utf-8")

    assert 'resolve(root, ".tmp")' in source
    assert 'resolve(root, "build")' in source
    assert "isInsideAllowedRoot" in source
    assert 'await run("cargo", ["clean"])' in source
    assert 'await runNpm(["ci", "--no-audit", "--no-fund"])' in source
    assert 'await runNpm(["run", "verify"])' in source
