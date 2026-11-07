from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

import pytest


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "tools/release/retire-builds.ps1"
PROTECTED = (
    "c35615da9dfb2055ee94f7a24f94f3ed09345c1f2b05c1a3cad753930cdb9730",
    "d5a7768eb80e1409a0f67dd74fdaec5e9dc094e71ce88222a78a8e76e1eece73",
    "87ecb3497974d5aa982c404beecd73e117fcd1f201b19ff3730b5066786d7715",
    "f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8",
)
RETIRED_ID = "a" * 64
pytestmark = pytest.mark.skipif(os.name != "nt", reason="Windows local paths and file-sharing semantics")


def _json(path: Path, value: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")


def _sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _quote(value: object) -> str:
    return "'" + str(value).replace("'", "''") + "'"


def _manifest(root: Path, build_id: str, files: dict[str, bytes]) -> Path:
    rows = []
    for relative, content in files.items():
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        os.utime(path, (time.time() - 30, time.time() - 30))
        rows.append({"path": relative, "size_bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()})
    path = root / "yichen-release-manifest.json"
    _json(path, {"schema_version": 2, "package_profile": "test", "build_id": build_id, "program_files": rows})
    return path


class Workspace:
    def __init__(self, path: Path):
        self.root = path / "workspace"
        self.script = self.root / "tools/release/retire-builds.ps1"
        self.script.parent.mkdir(parents=True)
        shutil.copy2(SCRIPT, self.script)
        self.build = self.root / "build"
        self.retired = self.build / "old-test"
        self.manifest = _manifest(self.retired, RETIRED_ID, {"a.bin": b"old-a", "b.bin": b"old-b", "c.bin": b"old-c"})
        for name, build_id in zip(("formal-base", "formal-active", "test11", "a08"), PROTECTED):
            _manifest(self.build / name, build_id, {"yichen.exe": b"keep-program"})
        self.source = self.root / ".validation/base7/receipt.json"
        _json(self.source, {"build_id": PROTECTED[3], "kind": "synthetic_source"})
        _json(self.root / ".validation/t11/plan.json", {
            "schema_version": 1,
            "kind": "seven_stage_internal_update_cpu_plan",
            "config": {"candidate_root": str(self.build / "test11"), "source_fresh_receipt": str(self.source)},
            "source_build_id": PROTECTED[3],
            "source_fresh": {"path": str(self.source), "sha256": _sha(self.source), "size_bytes": self.source.stat().st_size},
        })
        self.descriptor = self.root / "formal/active-release.json"
        _json(self.descriptor, {
            "schema_version": 1,
            "installation_root": "\\\\?\\" + str(self.descriptor.parent),
            "data_root": "\\\\?\\" + str(self.descriptor.parent / "data"),
            "base_build_id": PROTECTED[0], "active_build_id": PROTECTED[1], "previous_build_id": None,
        })
        self.plan_path = self.root / ".validation/retirement/plan.json"

    def run(self, mode: str = "Plan", *, plan_hash: str | None = None,
            locked: Path | None = None, image: Path | None = None,
            process_name: str | None = None, path_error: bool = False) -> subprocess.CompletedProcess[str]:
        # All fixture applications replace process enumeration; no machine process inventory is queried.
        process_result = "@()" if image is None else "[pscustomobject]@{ Path = " + _quote(image) + " }"
        if process_name is not None:
            properties = "[pscustomobject]@{ ProcessName = " + _quote(process_name)
            if path_error:
                process_result = ("& { $p = " + properties + " }; $p | Add-Member -MemberType ScriptProperty "
                                  "-Name Path -Value { throw 'synthetic inaccessible image path' }; $p }")
            else:
                process_result = properties + "; Path = " + ("$null" if image is None else _quote(image)) + " }"
        command = "function global:Get-Process { [CmdletBinding()] param(); " + process_result + " }\n"
        if locked is not None:
            command += ("$fixtureLock = [IO.File]::Open(" + _quote(locked) + ", [IO.FileMode]::Open, "
                        "[IO.FileAccess]::Read, [IO.FileShare]::None)\ntry {\n")
        command += ("& " + _quote(self.script) + " -Mode " + _quote(mode) + " -PlanPath " + _quote(self.plan_path)
                    + " -FormalDescriptorPath " + _quote(self.descriptor))
        if mode == "Apply":
            command += " -ExpectedPlanSha256 " + _quote(plan_hash if plan_hash is not None else _sha(self.plan_path))
        if locked is not None:
            command += "\n} finally { $fixtureLock.Dispose() }"
        return subprocess.run([shutil.which("pwsh") or "pwsh", "-NoProfile", "-Command", command],
                              capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)

    def plan(self) -> dict:
        result = self.run()
        assert result.returncode == 0, result.stderr
        return json.loads(self.plan_path.read_text(encoding="utf-8"))

    def result(self) -> dict:
        return json.loads((self.plan_path.parent / "apply-result.json").read_text(encoding="utf-8"))


@pytest.fixture
def workspace(tmp_path: Path) -> Workspace:
    return Workspace(tmp_path)


def test_plan_binds_metadata_without_opening_program_payload(workspace: Workspace) -> None:
    result = workspace.run(locked=workspace.retired / "a.bin")
    assert result.returncode == 0, result.stderr
    plan = json.loads(workspace.plan_path.read_text(encoding="utf-8"))
    assert len(plan["roots"]) == 1
    assert plan["roots"][0]["manifest"]["sha256"] == _sha(workspace.manifest)
    assert plan["roots"][0]["program"]["selected_file_count"] == 3
    assert "program_files" not in plan["roots"][0]
    assert not (workspace.plan_path.parent / "apply-claim.json").exists()


def test_apply_removes_only_owned_program_files_and_is_one_shot(workspace: Workspace) -> None:
    files = {
        "yichen.exe": b"program", "runtime/vendor/data/static.bin": b"dependency",
        "runtime/vendor/resource-data/static.bin": b"dependency-resource", "README.txt": b"keep-readme",
        "metadata.json": b"{}", "Data/person.txt": b"keep-data", "resource-data/letter.pdf": b"keep-resource",
        "runtime_state/state.bin": b"keep-state", "identity/key.bin": b"keep-identity",
        "release-source-inputs.json": b"{}",
    }
    _manifest(workspace.retired, RETIRED_ID, files)
    unknown = workspace.retired / "unknown-user-file.dat"
    unknown.write_bytes(b"keep-unknown")
    workspace.plan()
    result = workspace.run("Apply")
    assert result.returncode == 0, result.stderr
    removed = {"yichen.exe", "runtime/vendor/data/static.bin", "runtime/vendor/resource-data/static.bin"}
    for relative in files:
        assert (workspace.retired / relative).exists() == (relative not in removed)
    assert unknown.read_bytes() == b"keep-unknown"
    assert workspace.manifest.exists() and workspace.retired.is_dir()
    for name in ("formal-base", "formal-active", "test11", "a08"):
        assert (workspace.build / name / "yichen.exe").exists()
    state = workspace.result()
    assert state["status"] == "completed" and state["counts_are_complete"]
    assert state["roots"][0]["deleted_files"] == 3
    assert state["roots"][0]["deleted_logical_bytes"] == sum(len(files[name]) for name in removed)
    repeat = workspace.run("Apply")
    assert repeat.returncode != 0 and "no automatic resume" in repeat.stderr


@pytest.mark.parametrize("relative", ("../escape.bin", "runtime/../../escape.bin", "x:stream", "C:/escape.bin",
                                       "runtime\\escape.bin", "runtime//bad.bin", "Data./person.bin", "con.txt"))
def test_unsafe_manifest_paths_fail_before_plan_creation(workspace: Workspace, relative: str) -> None:
    manifest = json.loads(workspace.manifest.read_text(encoding="utf-8"))
    manifest["program_files"][0]["path"] = relative
    _json(workspace.manifest, manifest)
    result = workspace.run()
    assert result.returncode != 0 and "Unsafe manifest path" in result.stderr
    assert not workspace.plan_path.exists()
    assert (workspace.retired / "a.bin").read_bytes() == b"old-a"


def test_case_aliased_manifest_paths_are_rejected(workspace: Workspace) -> None:
    manifest = json.loads(workspace.manifest.read_text(encoding="utf-8"))
    manifest["program_files"].append({**manifest["program_files"][0], "path": "A.BIN"})
    _json(workspace.manifest, manifest)
    result = workspace.run()
    assert result.returncode != 0 and "Duplicate manifest path" in result.stderr


def test_newer_owned_file_is_preserved_and_reported(workspace: Workspace) -> None:
    workspace.plan()
    changed = workspace.retired / "b.bin"
    changed.write_bytes(b"possibly user replaced this")
    later = workspace.manifest.stat().st_mtime + 10
    os.utime(changed, (later, later))
    result = workspace.run("Apply")
    assert result.returncode == 0, result.stderr
    assert changed.exists()
    state = workspace.result()["roots"][0]
    assert state["preserved_newer_files"] == 1 and state["deleted_files"] == 2


def test_missing_program_ancestor_is_counted_as_missing_in_probe_and_removal(workspace: Workspace) -> None:
    _manifest(workspace.retired, RETIRED_ID, {
        "a.bin": b"old-a", "runtime/sub.exe": b"program", "runtime/resource.bin": b"dependency",
    })
    workspace.plan()
    (workspace.retired / "runtime/sub.exe").unlink()
    (workspace.retired / "runtime/resource.bin").unlink()
    (workspace.retired / "runtime").rmdir()
    result = workspace.run("Apply")
    assert result.returncode == 0, result.stderr
    state = workspace.result()
    assert state["status"] == "completed"
    assert state["roots"][0]["missing_files"] == 2
    assert state["roots"][0]["deleted_files"] == 1
    assert not (workspace.retired / "runtime").exists()


def test_non_directory_program_ancestor_still_fails_before_any_removal(workspace: Workspace) -> None:
    _manifest(workspace.retired, RETIRED_ID, {"a.bin": b"old-a", "runtime/sub.exe": b"program"})
    workspace.plan()
    (workspace.retired / "runtime/sub.exe").unlink()
    (workspace.retired / "runtime").rmdir()
    (workspace.retired / "runtime").write_bytes(b"unmanifested ordinary file")
    result = workspace.run("Apply")
    assert result.returncode != 0 and "Non-directory ancestor" in result.stderr
    assert (workspace.retired / "a.bin").exists()
    assert (workspace.retired / "runtime").read_bytes() == b"unmanifested ordinary file"
    assert workspace.result()["roots"] == []


def test_modified_manifest_stops_before_any_deletion(workspace: Workspace) -> None:
    workspace.plan()
    workspace.manifest.write_text(workspace.manifest.read_text(encoding="utf-8") + " ", encoding="utf-8")
    result = workspace.run("Apply")
    assert result.returncode != 0 and "Metadata binding changed" in result.stderr
    assert all((workspace.retired / name).exists() for name in ("a.bin", "b.bin", "c.bin"))
    assert workspace.result()["roots"] == []


@pytest.mark.parametrize("binding", ("descriptor", "current_plan", "source"))
def test_changed_formal_or_current_binding_fails_closed(workspace: Workspace, binding: str) -> None:
    workspace.plan()
    path = {"descriptor": workspace.descriptor, "current_plan": workspace.root / ".validation/t11/plan.json",
            "source": workspace.source}[binding]
    path.write_text(path.read_text(encoding="utf-8") + " ", encoding="utf-8")
    result = workspace.run("Apply")
    assert result.returncode != 0
    assert all((workspace.retired / name).exists() for name in ("a.bin", "b.bin", "c.bin"))


def test_previous_formal_build_is_also_protected(workspace: Workspace) -> None:
    previous = "b" * 64
    _manifest(workspace.build / "previous-formal", previous, {"yichen.exe": b"keep-previous"})
    descriptor = json.loads(workspace.descriptor.read_text(encoding="utf-8"))
    descriptor["previous_build_id"] = previous
    _json(workspace.descriptor, descriptor)
    plan = workspace.plan()
    assert previous in plan["bindings"]["protected_build_ids"]
    assert all(item["build_id"] != previous for item in plan["roots"])


def test_partial_failure_records_actual_success_and_stops(workspace: Workspace) -> None:
    workspace.plan()
    result = workspace.run("Apply", locked=workspace.retired / "b.bin")
    assert result.returncode != 0
    assert not (workspace.retired / "a.bin").exists()
    assert (workspace.retired / "b.bin").exists() and (workspace.retired / "c.bin").exists()
    state = workspace.result()
    assert state["status"] == "failed_stopped_no_resume" and state["counts_are_complete"]
    assert state["roots"][0]["status"] == "failed_stopped"
    assert state["roots"][0]["deleted_files"] == 1 and state["roots"][0]["deleted_logical_bytes"] == 5
    assert workspace.run("Apply").returncode != 0


@pytest.mark.parametrize("guard", ("running", "exclusive"))
def test_cold_guards_run_before_removal(workspace: Workspace, guard: str) -> None:
    _manifest(workspace.retired, RETIRED_ID, {"a.bin": b"old-a", "yichen.exe": b"program"})
    workspace.plan()
    image = workspace.retired / "yichen.exe"
    result = workspace.run("Apply", image=image if guard == "running" else None,
                           locked=image if guard == "exclusive" else None)
    assert result.returncode != 0
    assert (workspace.retired / "a.bin").exists() and image.exists()
    assert workspace.result()["roots"] == []


@pytest.mark.parametrize("path_error", (False, True))
@pytest.mark.parametrize("kind", ("program", "installer"))
def test_unreadable_related_process_fails_before_any_removal(
    workspace: Workspace, kind: str, path_error: bool,
) -> None:
    name = "unique-worker" if kind == "program" else "unique-setup"
    if kind == "program":
        _manifest(workspace.retired, RETIRED_ID, {"a.bin": b"old-a", "runtime/tools/unique-worker.exe": b"program"})
    else:
        _installer(workspace, "unique-setup.exe", workspace.retired, RETIRED_ID)
    workspace.plan()
    result = workspace.run("Apply", process_name=name.upper(), path_error=path_error)
    assert result.returncode != 0 and "Related retirement process has an unreadable or empty image path" in result.stderr
    assert (workspace.retired / "a.bin").exists()
    assert workspace.result()["roots"] == []


@pytest.mark.parametrize("path_error", (False, True))
@pytest.mark.parametrize("name", ("svchost", "python"))
def test_unreadable_names_not_in_target_manifests_do_not_block(
    workspace: Workspace, name: str, path_error: bool,
) -> None:
    _manifest(workspace.retired, RETIRED_ID, {"a.bin": b"old-a", "yichen.exe": b"program"})
    workspace.plan()
    result = workspace.run("Apply", process_name=name, path_error=path_error)
    assert result.returncode == 0, result.stderr
    assert not (workspace.retired / "a.bin").exists()


def test_python_is_related_only_when_owned_executable_is_actually_selected(workspace: Workspace) -> None:
    _manifest(workspace.retired, RETIRED_ID, {"a.bin": b"old-a", "runtime/ocr/python.exe": b"program"})
    workspace.plan()
    result = workspace.run("Apply", process_name="python.exe")
    assert result.returncode != 0 and "Related retirement process has an unreadable or empty image path: python" in result.stderr
    assert (workspace.retired / "a.bin").exists()


@pytest.mark.parametrize("keeper", ("formal-base", "formal-active", "test11", "a08"))
def test_known_protected_yichen_process_may_keep_running(workspace: Workspace, keeper: str) -> None:
    _manifest(workspace.retired, RETIRED_ID, {"a.bin": b"old-a", "yichen.exe": b"program"})
    workspace.plan()
    image = workspace.build / keeper / "yichen.exe"
    result = workspace.run("Apply", image=image, process_name="yichen")
    assert result.returncode == 0, result.stderr
    assert image.exists() and not (workspace.retired / "a.bin").exists()


def test_wrong_reviewed_plan_hash_cannot_claim_or_delete(workspace: Workspace) -> None:
    workspace.plan()
    result = workspace.run("Apply", plan_hash="0" * 64)
    assert result.returncode != 0 and "SHA256 mismatch" in result.stderr
    assert not (workspace.plan_path.parent / "apply-claim.json").exists()
    assert (workspace.retired / "a.bin").exists()


def _junction(path: Path, target: Path) -> None:
    result = subprocess.run([shutil.which("pwsh") or "pwsh", "-NoProfile", "-Command",
                             "New-Item -ItemType Junction -Path " + _quote(path) + " -Target " + _quote(target)],
                            capture_output=True, text=True, check=False)
    assert result.returncode == 0, result.stderr


def test_reparse_payload_path_cannot_escape_its_root(workspace: Workspace, tmp_path: Path) -> None:
    outside = tmp_path / "outside"
    outside.mkdir()
    sentinel = outside / "escape.bin"
    sentinel.write_bytes(b"outside")
    link = workspace.retired / "link"
    _junction(link, outside)
    manifest = json.loads(workspace.manifest.read_text(encoding="utf-8"))
    manifest["program_files"] = [{"path": "link/escape.bin", "size_bytes": 7, "sha256": "0" * 64}]
    _json(workspace.manifest, manifest)
    workspace.plan()
    result = workspace.run("Apply")
    assert result.returncode != 0 and "Reparse point rejected" in result.stderr
    assert sentinel.read_bytes() == b"outside"
    os.rmdir(link)


def test_protected_build_root_and_reparse_child_are_rejected(workspace: Workspace, tmp_path: Path) -> None:
    _manifest(workspace.build / "Data", "b" * 64, {"personal.bin": b"keep"})
    result = workspace.run()
    assert result.returncode != 0 and "Protected build root" in result.stderr
    assert (workspace.build / "Data/personal.bin").exists()
    shutil.rmtree(workspace.build / "Data")
    outside = tmp_path / "outside"
    outside.mkdir()
    link = workspace.build / "linked"
    _junction(link, outside)
    result = workspace.run()
    assert result.returncode != 0 and "reparse point" in result.stderr
    assert outside.is_dir()
    os.rmdir(link)


def _installer(workspace: Workspace, name: str, source: Path, build_id: str, *, cpu: bool = False) -> Path:
    output = workspace.build / name
    output.write_bytes(b"installer")
    os.utime(output, (time.time() - 30, time.time() - 30))
    companion = output.with_name(output.name + ".cpu-data.zip")
    receipt = {"schema_version": 2, "kind": "fresh_or_managed_program_update_test_installer", "package_profile": "test",
               "build_id": build_id, "source_root": str(source), "output": str(output), "length": output.stat().st_size,
               "sha256": _sha(output), "cpu_data_companion": None}
    if cpu:
        companion.write_bytes(b"companion")
        os.utime(companion, (time.time() - 30, time.time() - 30))
        receipt["cpu_data_companion"] = {"build_id": build_id, "file_suffix": ".cpu-data.zip",
                                           "length": companion.stat().st_size, "sha256": _sha(companion)}
    metadata = output.with_name(output.name + ".json")
    _json(metadata, receipt)
    return metadata


def test_only_exact_associated_installers_are_removed(workspace: Workspace) -> None:
    metadata = _installer(workspace, "old.exe", workspace.retired, RETIRED_ID, cpu=True)
    kept = _installer(workspace, "formal.exe", workspace.build / "formal-active", PROTECTED[1], cpu=True)
    orphan = workspace.build / "orphan.exe.cpu-data.zip"
    orphan.write_bytes(b"unknown")
    _json(workspace.build / "unbound.exe.json", {"schema_version": 1})
    plan = workspace.plan()
    assert len(plan["installers"]) == 1 and len(plan["preserved_installer_metadata"]) == 2
    result = workspace.run("Apply")
    assert result.returncode == 0, result.stderr
    assert metadata.exists() and kept.exists() and orphan.exists()
    assert not (workspace.build / "old.exe").exists() and not (workspace.build / "old.exe.cpu-data.zip").exists()
    assert (workspace.build / "formal.exe").exists() and (workspace.build / "formal.exe.cpu-data.zip").exists()
    assert workspace.result()["roots"][-1]["deleted_files"] == 2


def test_changed_installer_binding_prevents_all_deletion(workspace: Workspace) -> None:
    metadata = _installer(workspace, "old.exe", workspace.retired, RETIRED_ID)
    workspace.plan()
    metadata.write_text(metadata.read_text(encoding="utf-8") + " ", encoding="utf-8")
    result = workspace.run("Apply")
    assert result.returncode != 0 and "Metadata binding changed" in result.stderr
    assert (workspace.retired / "a.bin").exists() and (workspace.build / "old.exe").exists()
