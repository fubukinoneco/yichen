"""Wrapper diagnostics are side evidence; all runtime fixtures are inert and I:-local."""
from __future__ import annotations

import configparser
import hashlib
import importlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

import pytest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tools/release"))
fresh = importlib.import_module("verify_internal_release_fresh")


def diagnostic(pid=71, code=2, *, mode="fresh"):
    return ("[diagnostic]\r\nschema_version=1\r\npid=" + str(pid)
            + "\r\nevidence_role=observation_only\r\n[event_1]\r\nstage=synthetic_helper\r\nstatus=failed\r\nmode="
            + mode + "\r\nhelper_exit=2\r\nerror_code=maintenance.synthetic_failure\r\ncode_source=helper\r\n"
            + "[final]\r\nbusiness_exit=" + str(code) + "\r\nevent_count=1\r\ncomplete=true\r\n")


@pytest.mark.parametrize("code", [0, 2, 3, 10, 20, 30])
def test_diagnostic_proves_observation_not_success(tmp_path, code):
    path = tmp_path / "diagnostic.ini"
    path.write_text(diagnostic(code=code), encoding="utf-16")
    result = fresh.read_installer_diagnostic(path, expected_pid=71, expected_exit=code)
    assert result["business_exit"] == code
    assert result["evidence_role"] == "observation_only"
    assert "status" not in result


@pytest.mark.parametrize("mutation", [
    lambda text: text.replace("pid=71", "pid=72"),
    lambda text: text.replace("business_exit=2", "business_exit=0"),
    lambda text: text.replace("schema_version=1", "schema_version=2"),
    lambda text: text.replace("complete=true", "complete=false"),
    lambda text: text.replace("event_count=1", "event_count=129"),
    lambda text: text.replace("[event_1]", "[event_2]"),
    lambda text: text.replace("[final]", "[extra]\r\nsecret=unexpected\r\n[final]"),
    lambda text: text.replace("pid=71", "pid=71\r\npid=71"),
    lambda text: text + "[final]\r\ncomplete=true\r\n",
    lambda text: text.replace("[diagnostic]", "[DEFAULT]\r\nsecret=unexpected\r\n[diagnostic]"),
    lambda text: text.replace("[diagnostic]", "[DEFAULT]\r\n[diagnostic]"),
    lambda text: text.replace("code_source=helper", "code_source=helper\r\nmessage=not_a_public_field"),
    lambda text: text.replace("error_code=maintenance.synthetic_failure", "error_code=maintenance.synthetic_failure\r\n  secret"),
    lambda text: text.replace("mode=fresh", "mode=update"),
    lambda text: text.split("[final]", 1)[0],
], ids=["pid_mismatch", "exit_mismatch", "schema_mismatch", "incomplete", "count_limit", "sequence_gap",
        "extra_section", "duplicate_key", "duplicate_final", "default_fields", "empty_default",
        "extra_event_field", "multiline_value", "mode_mismatch", "missing_final"])
def test_diagnostic_rejects_unbound_partial_or_injected_evidence(tmp_path, mutation):
    path = tmp_path / "diagnostic.ini"
    path.write_text(mutation(diagnostic()), encoding="utf-16")
    with pytest.raises(ValueError, match=r"^release.installer_diagnostic_unproved$"):
        fresh.read_installer_diagnostic(path, expected_pid=71, expected_exit=2)


@pytest.mark.parametrize("raw", [b"missing BOM", b"\xff\xfe\x00", b"\xff\xfe" + b"a" * 131072],
                         ids=["missing_bom", "odd_utf16le_byte_count", "over_byte_limit"])
def test_diagnostic_bounds_encoding_and_bytes(tmp_path, raw):
    path = tmp_path / "diagnostic.ini"
    path.write_bytes(raw)
    with pytest.raises(ValueError, match=r"^release.installer_diagnostic_unproved$"):
        fresh.read_installer_diagnostic(path, expected_pid=71, expected_exit=2)


def test_update_diagnostic_can_start_before_the_requested_mode_is_parsed(tmp_path):
    text = diagnostic(mode="update").replace("[final]", "[event_2]\r\nstage=update_helper\r\nstatus=failed\r\nmode=update\r\nhelper_exit=2\r\nerror_code=unclassified\r\ncode_source=unclassified\r\n[final]")
    text = text.replace("mode=update", "mode=fresh", 1).replace("event_count=1", "event_count=2")
    path = tmp_path / "diagnostic.ini"
    path.write_text(text, encoding="utf-16")
    assert fresh.read_installer_diagnostic(path, expected_pid=71, expected_exit=2, expected_mode="update")["complete"]


@pytest.mark.parametrize("change", [None, "stage", "mode", "code", "source", "helper_exit"])
def test_only_actual_interactive_retention_decline_is_an_admitted_diagnostic(tmp_path, change):
    path = tmp_path / "not_configured_as_a_file.ini"
    text = (diagnostic(mode="update").replace("stage=synthetic_helper", "stage=update_retention_consent")
            .replace("status=failed", "status=cancelled").replace("helper_exit=2", "helper_exit=")
            .replace("error_code=maintenance.synthetic_failure", "error_code=installer.retention_confirmation_declined")
            .replace("code_source=helper", "code_source=wrapper"))
    replacements = {"stage": ("stage=update_retention_consent", "stage=another_step"), "mode": ("mode=update", "mode=fresh"),
                    "code": ("installer.retention_confirmation_declined", "installer.another_reason"),
                    "source": ("code_source=wrapper", "code_source=helper"), "helper_exit": ("helper_exit=", "helper_exit=2")}
    if change is not None:
        with pytest.raises(ValueError, match="installer_diagnostic_unproved"):
            fresh.read_installer_diagnostic(path, expected_pid=71, expected_exit=2,
                expected_mode="fresh" if change == "mode" else "update", pinned_raw=text.replace(*replacements[change]).encode("utf-16"))
    else:
        report = fresh.read_installer_diagnostic(path, expected_pid=71, expected_exit=2,
                                                 expected_mode="update", pinned_raw=text.encode("utf-16"))
        assert report["events"][0]["status"] == "cancelled"


def synthetic_fresh(monkeypatch, tmp_path, *, supported=True, first_exit=0, malformed=False, unclassified_refusal=False):
    candidate, evidence = tmp_path / "candidate", tmp_path / "evidence"
    candidate.mkdir()
    installer = tmp_path / "synthetic-never-executed.exe"
    installer.write_bytes(b"inert test marker, never an executable")
    manifest = {"package_profile": "internal", "release_channel": "internal", "release_role": "baseline",
                "temporary_auth_bypass_capable": False, "build_id": "a" * 64}
    (candidate / "yichen-release-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    compiled = {"build_id": manifest["build_id"], "fresh_only": True, "release_role": "baseline",
                "package_profile": "internal", "status": "compiled_not_runtime_accepted",
                "sha256": hashlib.sha256(installer.read_bytes()).hexdigest(), "source_root": str(candidate),
                "output": str(installer)}
    if supported:
        compiled["installer_diagnostic_schema_version"] = 1
    Path(str(installer) + ".json").write_text(json.dumps(compiled), encoding="utf-8")
    monkeypatch.setattr(fresh, "owned", lambda path, area: path)
    monkeypatch.setattr(fresh, "companion_binding", lambda *args: None)
    calls = []

    class FakeProcess:
        def __init__(self, arguments, **kwargs):
            calls.append(arguments)
            self.pid = 70 + len(calls)
            self.arguments = arguments

        def wait(self):
            code = first_exit if len(calls) == 1 else 2 if len(calls) == 2 else 0
            if len(calls) == 1 and code == 0:
                target = evidence / "installed-baseline"
                target.mkdir()
                shutil.copyfile(candidate / "yichen-release-manifest.json", target / "yichen-release-manifest.json")
            for value in self.arguments:
                if value.startswith("/DIAGNOSTIC="):
                    path = Path(value.split("=", 1)[1])
                    text = diagnostic(self.pid, code)
                    if len(calls) == 2 and not unclassified_refusal:
                        text = text.replace("stage=synthetic_helper", "stage=fresh_target_probe")
                        text = text.replace("maintenance.synthetic_failure", "installer.target_exists")
                        text = text.replace("code_source=helper", "code_source=wrapper")
                    path.write_text("partial" if malformed else text, encoding="utf-16")
            return code

    monkeypatch.setattr(fresh.subprocess, "Popen", FakeProcess)
    return candidate, installer, evidence, calls


@pytest.mark.skipif(os.name != "nt", reason="fresh acceptance is Windows-only")
def test_fresh_failure_retains_actual_exit_in_steps_and_never_retries(monkeypatch, tmp_path):
    candidate, installer, evidence, calls = synthetic_fresh(monkeypatch, tmp_path, first_exit=2)
    with pytest.raises(ValueError, match="release.actual_step_failed:fresh-install:2"):
        fresh.execute(candidate, installer, evidence, installer_diagnostics=True)
    report = json.loads((evidence / "receipt.json").read_text(encoding="utf-8"))
    actual = json.loads((evidence / "fresh-install.exit.json").read_text(encoding="utf-8"))
    assert report["steps"] == [actual]
    assert actual["natural_exit_code"] == 2
    assert report["installer_diagnostics"]["observations"][0]["business_exit"] == 2
    assert report["status"] == "HOLD_failed_or_unknown_no_replay"
    assert len(calls) == 1 and report["automatic_retries"] == report["application_starts"] == 0


@pytest.mark.skipif(os.name != "nt", reason="fresh acceptance is Windows-only")
def test_missing_diagnostic_does_not_change_real_success_exit(monkeypatch, tmp_path):
    candidate, installer, evidence, calls = synthetic_fresh(monkeypatch, tmp_path, malformed=True)
    with pytest.raises(ValueError, match="release.installer_diagnostic_unproved"):
        fresh.execute(candidate, installer, evidence, installer_diagnostics=True)
    report = json.loads((evidence / "receipt.json").read_text(encoding="utf-8"))
    assert report["status"] == "HOLD_failed_or_unknown_no_replay"
    assert report["steps"][0]["natural_exit_code"] == 0
    assert report["installer_diagnostics"]["observations"][0]["status"] == "unproved"
    assert len(calls) == 1


@pytest.mark.skipif(os.name != "nt", reason="fresh acceptance is Windows-only")
def test_legacy_wrapper_default_does_not_receive_new_option(monkeypatch, tmp_path):
    candidate, installer, evidence, calls = synthetic_fresh(monkeypatch, tmp_path, supported=False)
    report = fresh.execute(candidate, installer, evidence)
    assert report["status"] == "passed"
    assert report["installer_diagnostics"]["status"] == "legacy_unsupported"
    assert len(calls) == 3
    assert all(not any(arg.startswith("/DIAGNOSTIC=") for arg in call) for call in calls)


@pytest.mark.skipif(os.name != "nt", reason="fresh acceptance is Windows-only")
def test_explicit_diagnostics_on_legacy_stops_before_business_attempt(monkeypatch, tmp_path):
    candidate, installer, evidence, calls = synthetic_fresh(monkeypatch, tmp_path, supported=False)
    with pytest.raises(ValueError, match="release.installer_diagnostics_unsupported"):
        fresh.execute(candidate, installer, evidence, installer_diagnostics=True)
    assert calls == []
    assert json.loads((evidence / "receipt.json").read_text())["status"] == "HOLD_failed_or_unknown_no_replay"


@pytest.mark.skipif(os.name != "nt", reason="fresh acceptance is Windows-only")
def test_new_wrapper_diagnostics_use_unique_files_and_keep_D_last(monkeypatch, tmp_path):
    candidate, installer, evidence, calls = synthetic_fresh(monkeypatch, tmp_path)
    report = fresh.execute(candidate, installer, evidence, installer_diagnostics=True)
    assert report["status"] == "passed"
    assert report["installer_diagnostics"]["status"] == "observed"
    assert [item["business_exit"] for item in report["installer_diagnostics"]["observations"]] == [0, 2]
    assert calls[0][-1].startswith("/D=") and calls[1][-1].startswith("/D=")
    assert calls[0][-2] != calls[1][-2]


@pytest.mark.skipif(os.name != "nt", reason="fresh acceptance is Windows-only")
def test_exit_two_does_not_prove_the_existing_target_reason_when_diagnostics_are_requested(monkeypatch, tmp_path):
    candidate, installer, evidence, calls = synthetic_fresh(monkeypatch, tmp_path, unclassified_refusal=True)
    with pytest.raises(ValueError, match="release.existing_target_refusal_unproved"):
        fresh.execute(candidate, installer, evidence, installer_diagnostics=True)
    report = json.loads((evidence / "receipt.json").read_text())
    assert [step["natural_exit_code"] for step in report["steps"]] == [0, 2]
    assert len(calls) == 2 and report["status"] == "HOLD_failed_or_unknown_no_replay"


@pytest.fixture(scope="module")
def nsis_compiler():
    if os.name != "nt":
        pytest.skip("real NSIS fixtures require Windows")
    compiler = Path(os.environ.get("YICHEN_TEST_MAKENSIS", ROOT / ".validation/r13-20261016/nsis-tool/portable-a01/nsis-3.13/Bin/makensis.exe"))
    if not compiler.is_file():
        if os.environ.get("YICHEN_TEST_MAKENSIS"):
            pytest.fail("explicit YICHEN_TEST_MAKENSIS does not exist")
        pytest.skip("set YICHEN_TEST_MAKENSIS to run the real synthetic NSIS fixtures")
    requested = os.environ.get("YICHEN_NSIS_DIAGNOSTIC_EVIDENCE")
    if requested:
        root = Path(requested).absolute()
        if not root.is_relative_to(ROOT) or root == ROOT:
            pytest.fail("synthetic NSIS evidence must remain inside this checkout")
        root.mkdir()
    else:
        (ROOT / ".tmp").mkdir(exist_ok=True)
        root = Path(tempfile.mkdtemp(prefix="installer-diagnostics-", dir=ROOT / ".tmp"))
    def compile_script(name, script, defines):
        output = root / f"{name}.exe"
        command = [str(compiler), "/NOCONFIG", "/INPUTCHARSET", "UTF8", "/V2", f"/DOUTPUT_EXE={output}", *defines, str(script)]
        result = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=90,
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        (root / f"{name}.compile.stdout.log").write_bytes(result.stdout)
        (root / f"{name}.compile.stderr.log").write_bytes(result.stderr)
        assert result.returncode == 0, f"synthetic NSIS compile failed; see {root / (name + '.compile.stdout.log')}"
        return output

    return root, compile_script


@pytest.fixture(scope="module")
def real_nsis(nsis_compiler):
    root, compile_script = nsis_compiler
    payload = root / "inert-payload"
    payload.mkdir()
    (payload / "synthetic.txt").write_text("inert fixture only; no helper, App or Data", encoding="ascii")
    common = [f"/DPAYLOAD_ROOT={payload}", "/DPAYLOAD_BUILD_ID=" + "a" * 64,
              "/DPAYLOAD_REQUIRED_BYTES=67108864", "/DPAYLOAD_REQUIRED_KIB=65536", "/DPAYLOAD_VERSION=0.0.0-synthetic"]
    plain = compile_script("synthetic-wrapper", ROOT / "tools/release/windows-test-installer.nsi", common)
    cpu = compile_script("synthetic-cpu-wrapper", ROOT / "tools/release/windows-test-installer.nsi",
                         [*common, "/DPAYLOAD_CPU_DATA=1", "/DPAYLOAD_CPU_DATA_LENGTH=1", "/DPAYLOAD_CPU_DATA_SHA256=" + "b" * 64])
    inert_helper = compile_script("inert-zero-helper", ROOT / "tests/release/fixtures/windows-installer-contract.nsi",
                                  ["/DINERT_HELPER_EXIT=0"])
    report_payload = root / "inert-no-report-payload"
    (report_payload / "runtime/maintenance").mkdir(parents=True)
    shutil.copyfile(inert_helper, report_payload / "runtime/maintenance/yichen-updater.exe")
    report_common = [value for value in common if not value.startswith("/DPAYLOAD_ROOT=")]
    no_report = compile_script("synthetic-no-report-wrapper", ROOT / "tools/release/windows-test-installer.nsi",
        [*report_common, f"/DPAYLOAD_ROOT={report_payload}", "/DPAYLOAD_CPU_DATA=1",
         "/DPAYLOAD_CPU_DATA_LENGTH=1", "/DPAYLOAD_CPU_DATA_SHA256=" + "b" * 64])
    return {"root": root, "plain": plain, "cpu": cpu, "no_report": no_report, "compile": compile_script}


def test_real_nsis_parses_bound_update_as_a_restriction_not_consent(nsis_compiler):
    # Compile the production option decoder with no payload, callbacks, pages
    # or executable installer section. Only the process exit code is observable.
    root, compile_script = nsis_compiler
    source = (ROOT / "tools/release/windows-test-installer.nsi").read_text(encoding="utf-8")
    decoder = source.split('!insertmacro DiagnosticEvent "options" "started" "" "" "none"\n', 1)[1]
    decoder = decoder.split('!insertmacro DiagnosticEvent "options" "passed" "" "" "none"', 1)[0]
    script = root / "read-options-only.nsi"
    variables = ("InstallMode", "BoundUpdateRoot", "SilentConfirmed", "UpdateRoot", "BackupRoot",
                 "ReceiptPath", "ResultPath", "ReceiptExplicit", "ResultExplicit")
    script.write_text("""Unicode true
RequestExecutionLevel user
!include "FileFunc.nsh"
!define PAYLOAD_PROGRAM_ARCHIVE 1
!define PAYLOAD_FRESH_ONLY 0
OutFile "${OUTPUT_EXE}"
""" + "".join(f"Var {name}\n" for name in variables) + """Function .onInit
  StrCpy $InstallMode "fresh"
  StrCpy $SilentConfirmed "0"
  ${GetParameters} $R0
""" + decoder + """
  StrCmpS $InstallMode "update" 0 invalid_options
  StrCmpS $BoundUpdateRoot "" ordinary_update
  StrCmpS $BoundUpdateRoot "no install" 0 invalid_options
  StrCmpS $ReceiptPath "preview receipt" 0 invalid_options
  StrCmpS $ResultPath "result file" 0 invalid_options
  StrCmpS $UpdateRoot $BoundUpdateRoot 0 invalid_options
  SetErrorLevel 41
  Quit
ordinary_update:
  SetErrorLevel 42
  Quit
invalid_options:
  SetErrorLevel 2
  Quit
FunctionEnd
Section
  SetErrorLevel 99
SectionEnd
""", encoding="utf-8")
    executable = compile_script("read-options-only", script, [])
    collector = importlib.import_module("collect-setup-rehearsal")
    actual = collector._bound_command(executable, "no install", "preview receipt", "result file", "observation log")
    paths = ['/TARGET="no install"', '/RECEIPT="preview receipt"', '/RESULT="result file"']
    for flags, expected in [
        (None, 41), (["/UPDATE", *paths], 42),
        (["/S", "/UPDATE", *paths, "/CONFIRMUPDATE"], 42),
        (["/S", "/UPDATEBOUND", *paths, "/CONFIRMUPDATE"], 2),
        (["/UPDATEBOUND", *paths, "/CONFIRMUPDATE"], 2),
        (["/UPDATEBOUND", *paths, "/BACKUP=other"], 2),
        (["/UPDATEBOUND", *paths, "/REPAIR"], 2),
        (["/UPDATEBOUND", *paths[1:]], 2), (["/UPDATEBOUND", *paths[:-1]], 2),
        (["/UPDATEBOUND", paths[0], paths[2]], 2), (["/UPDATEOTHER", *paths], 2),
        (["/UPDATE", *paths, "/RECOVER"], 2),
        (["/S", "/UPDATE", *paths, "/CONFIRMUPDATE", "/RECOVER=existing"], 2),
        (["/UPDATE", *paths, "/CONFIRMRECOVER"], 2),
    ]:
        command = actual if flags is None else f'"{executable}" ' + " ".join(flags)
        result = subprocess.run(command, executable=executable, cwd=root, timeout=15,
                                env=dict(os.environ, TEMP=str(root), TMP=str(root)),
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        assert result.returncode == expected, flags
    for bad_target in ('no" /UPDATE', "no\r\n", "a" * 1024, "trailing\\"):
        with pytest.raises(ValueError):
            collector._bound_command(executable, bad_target, "p", "r", "d")


def run_wrapper(real_nsis, name, *, cpu=False, existing=False, companion=False, update=False, diagnostic_path=None,
                no_diagnostic=False, no_report=False):
    root = real_nsis["root"]
    case = root / name
    case.mkdir()
    temporary = case / "private-temp"
    temporary.mkdir()
    target = case / "never-installed-target"
    if existing:
        target.mkdir()
    installer = case / "synthetic.exe"
    shutil.copyfile(real_nsis["no_report"] if no_report else real_nsis["cpu"] if cpu else real_nsis["plain"], installer)
    if companion:
        Path(str(installer) + ".cpu-data.zip").write_bytes(b"inert-not-a-zip")
    log = diagnostic_path or case / "wrapper-diagnostic.ini"
    args = [str(installer), "/S"]
    if not no_diagnostic:
        args.append(f"/DIAGNOSTIC={log}")
    if update:
        backup = case / "backup"
        backup.mkdir()
        args.extend(["/UPDATE", f"/TARGET={target}", f"/BACKUP={backup}", f"/RECEIPT={case / 'never-created-preview.json'}",
                     f"/RESULT={case / 'never-created-result.json'}", "/CONFIRMUPDATE"])
    else:
        args.append(f"/D={target}")
    row = fresh.run_step(case, "synthetic-wrapper", args, {2}, temporary_directory=temporary)
    return case, target, log, row


def test_real_wrapper_existing_target_refuses_before_payload_and_records_true_exit(real_nsis):
    case, target, log, row = run_wrapper(real_nsis, "existing-target", cpu=True, existing=True)
    result = fresh.read_installer_diagnostic(log, expected_pid=row["pid"], expected_exit=2)
    assert any(event["error_code"] == "installer.target_exists" for event in result["events"])
    assert not any(event["stage"] == "payload_extract" for event in result["events"])
    assert list(target.iterdir()) == []


def test_real_wrapper_accepts_an_explicit_unicode_and_space_diagnostic_filename(real_nsis):
    log = real_nsis["root"] / "\u8bca\u65ad file-\U0001f4c4.ini"
    case, target, log, row = run_wrapper(real_nsis, "unicode case", existing=True, diagnostic_path=log)
    assert fresh.read_installer_diagnostic(log, expected_pid=row["pid"], expected_exit=2)["complete"]
    assert list(target.iterdir()) == []


@pytest.mark.parametrize("case_name,cpu,companion,stage,code", [
    ("missing-companion", True, False, "cpu_companion_presence", "installer.cpu_companion_missing"),
    ("missing-cpu-helper", True, True, "cpu_prepare_helper", "installer.helper_launch_failed"),
    ("missing-fresh-helper", False, False, "fresh_install_helper", "installer.helper_launch_failed"),
])
def test_real_wrapper_distinguishes_preparation_and_helper_failures(real_nsis, case_name, cpu, companion, stage, code):
    case, target, log, row = run_wrapper(real_nsis, case_name, cpu=cpu, companion=companion)
    result = fresh.read_installer_diagnostic(log, expected_pid=row["pid"], expected_exit=2)
    failure = next(event for event in result["events"] if event["stage"] == stage and event["status"] == "failed")
    assert failure["error_code"] == code
    if stage.endswith("_helper"):
        assert failure["helper_exit"] == "error"
        assert failure["code_source"] == "wrapper"
    assert not target.exists()


def test_real_wrapper_update_uses_the_same_diagnostic_contract_without_applying(real_nsis):
    case, target, log, row = run_wrapper(real_nsis, "update-preview-only", existing=True, update=True)
    result = fresh.read_installer_diagnostic(log, expected_pid=row["pid"], expected_exit=2, expected_mode="update")
    assert any(event["stage"] == "update_preview_helper" and event["status"] == "failed" for event in result["events"])
    assert not any(event["stage"] == "update_helper" for event in result["events"])
    assert list(target.iterdir()) == [] and not (case / "never-created-preview.json").exists()


def test_real_wrapper_separates_cpu_helper_success_from_report_failure(real_nsis):
    case, target, log, row = run_wrapper(real_nsis, "cpu-report-unreadable", no_report=True, companion=True)
    result = fresh.read_installer_diagnostic(log, expected_pid=row["pid"], expected_exit=2)
    assert any(event["stage"] == "cpu_prepare_helper" and event["helper_exit"] == "0"
               and event["status"] == "passed" for event in result["events"])
    assert any(event["stage"] == "cpu_candidate_report" and event["helper_exit"] == "0"
               and event["error_code"] == "installer.cpu_candidate_report_unreadable"
               and event["code_source"] == "wrapper" for event in result["events"])
    assert not target.exists()  # The child is a declared no-op, never an installation.


def test_real_v2_wrapper_has_no_second_prepare_or_dependency_fallback_after_archive_refusal(real_nsis):
    root, compile_script = real_nsis["root"], real_nsis["compile"]
    payload = root / "synthetic-archive-payload"
    (payload / "runtime/maintenance").mkdir(parents=True)
    helper = compile_script("inert-reject-archive-helper", ROOT / "tests/release/fixtures/windows-installer-contract.nsi",
                            ["/DINERT_HELPER_EXIT=2"])
    shutil.copyfile(helper, payload / "runtime/maintenance/yichen-updater.exe")
    descriptor = payload / "inert-program-descriptor.json"
    descriptor.write_text("{}", encoding="ascii")
    installer = compile_script("synthetic-archive-wrapper", ROOT / "tools/release/windows-test-installer.nsi",
        [f"/DPAYLOAD_ROOT={payload}", "/DPAYLOAD_PROGRAM_ARCHIVE=1", f"/DPAYLOAD_PROGRAM_DESCRIPTOR={descriptor}",
         "/DPAYLOAD_PROGRAM_DESCRIPTOR_SHA256=" + "b" * 64, "/DPAYLOAD_BUILD_ID=" + "a" * 64,
         "/DPAYLOAD_REQUIRED_BYTES=67108864", "/DPAYLOAD_REQUIRED_KIB=65536"])
    stage = root / "synthetic-archive-probe"
    stage.mkdir()
    log, target = stage / "diagnostic.ini", stage / "must-not-install"
    row = fresh.run_step(stage, "synthetic-archive-wrapper",
        [str(installer), "/S", f"/DIAGNOSTIC={log}", f"/D={target}"], {2}, temporary_directory=stage)
    events = fresh.read_installer_diagnostic(log, expected_pid=row["pid"], expected_exit=2)["events"]
    assert any(event["stage"] == "program_bootstrap" and event["status"] == "passed" for event in events)
    assert any(event["stage"] == "fresh_install_helper" and event["helper_exit"] == "2" for event in events)
    assert not any(event["stage"] in {"program_prepare_helper", "fresh_dependency_helper"} for event in events)
    assert not target.exists()


def test_real_wrapper_existing_diagnostic_and_default_mode_do_not_change_business(real_nsis):
    root = real_nsis["root"]
    preserved = root / "do-not-overwrite.ini"
    preserved.write_bytes(b"preexisting fixture bytes must survive")
    case, target, log, row = run_wrapper(real_nsis, "existing-diagnostic", existing=True, diagnostic_path=preserved)
    assert row["natural_exit_code"] == 2 and preserved.read_bytes() == b"preexisting fixture bytes must survive"
    case, target, log, row = run_wrapper(real_nsis, "no-diagnostic", existing=True, no_diagnostic=True)
    assert row["natural_exit_code"] == 2 and not log.exists()


def test_real_shared_contract_first_plugin_unicode_safety_and_error_preservation(real_nsis):
    root, compile_script = real_nsis["root"], real_nsis["compile"]
    case = root / "shared-contract"
    case.mkdir()
    temporary = case / "private-temp"
    temporary.mkdir()
    redirect_target, redirect = case / "redirect-target", case / "redirect-parent"
    redirect_target.mkdir()
    environment = os.environ.copy()
    environment["YICHEN_TEST_JUNCTION"] = str(redirect)
    environment["YICHEN_TEST_JUNCTION_TARGET"] = str(redirect_target)
    result = subprocess.run(["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command",
        "New-Item -ItemType Junction -Path $env:YICHEN_TEST_JUNCTION -Target $env:YICHEN_TEST_JUNCTION_TARGET | Out-Null"],
        env=environment, capture_output=True, timeout=30, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    assert result.returncode == 0, "synthetic I:-local reparse fixture creation failed"
    unicode_name = "\u8bca\u65ad-\U0001f4c4.ini"
    try:
        exe = compile_script("synthetic-contract", ROOT / "tests/release/fixtures/windows-installer-contract.nsi", [
            f"/DEVIDENCE_ROOT={case}", f"/DCONTRACT_INCLUDE={ROOT / 'tools/release/windows-test-installer-contract.nsh'}",
            f"/DDIAGNOSTIC_UNICODE_NAME={unicode_name}", f"/DREPARSE_TEST_PARENT={redirect}"])
        row = fresh.run_step(case, "synthetic-contract", [str(exe)], {0}, temporary_directory=temporary)
        result = fresh.read_installer_diagnostic(case / unicode_name, expected_pid=row["pid"], expected_exit=2)
        codes = {event["stage"]: event["error_code"] for event in result["events"]}
        assert codes["synthetic_plain_helper"] == "maintenance.synthetic_failure"
        assert codes["synthetic_json_helper"] == "maintenance.synthetic_json_failure"
        assert codes["synthetic_unknown_helper"] == codes["synthetic_injection"] == "unclassified"
        text = (case / unicode_name).read_text(encoding="utf-16")
        assert "synthetic-secret" not in text and "synthetic-password" not in text and "[evil]" not in text
        parser = configparser.ConfigParser(interpolation=None)
        parser.read(case / "fixture-results.ini", encoding="utf-16")
        assert parser["fixture"]["status"] == "passed" and parser["fixture"]["first_plugin_probe"] == "exists"
        assert dict(parser["setup_recovery"]) == {"committed": "0", "retained": "10", "rolled_back": "20",
                                                   "declined": "3", "refused": "2", "uncertain": "30", "unknown": "30"}
        previews = parser["retention_previews"]
        for accepted in ("preserve_warning", "preserve_protected", "preserve_local_and_warning"):
            assert previews[accepted] == "true"
        for refused in ("combined_p17_conflict", "combined_invalid_local_flag", "combined_invalid_warning_flag",
                        "combined_no_retention_offer", "combined_missing_slot", "combined_missing_destination"):
            assert previews[refused] == "false"
        retention_results = parser["results"]
        assert retention_results["approved_preservation"] == "0"
        for unproved in ("unapproved_preservation", "stale_preservation_digest", "protected_retired"):
            assert retention_results[unproved] == "30"
        assert parser["diagnostic"]["registers_error_and_business_exit"] == "preserved"
        assert parser["diagnostic"]["existing_file"] == parser["diagnostic"]["reparse_parent"] == "refused"
        assert not list(redirect_target.iterdir()) and not (case / "missing-parent").exists()
        assert not (case.parent / "escape.ini").exists()
        with pytest.raises(ValueError, match="release.installer_diagnostic_unproved"):
            fresh.read_installer_diagnostic(case / "partial.ini", expected_pid=row["pid"], expected_exit=2)
        with pytest.raises(ValueError, match="release.installer_diagnostic_unproved"):
            fresh.read_installer_diagnostic(case / "event-limit.ini", expected_pid=row["pid"], expected_exit=2)
        assert (case / "event-limit.ini").stat().st_size <= 131072
    finally:
        os.rmdir(redirect)  # Remove only the junction itself, never its target or an ancestor.


def test_real_diagnostic_argument_over_capacity_is_rejected_before_copy(real_nsis):
    root, compile_script = real_nsis["root"], real_nsis["compile"]
    case = root / "over-capacity-option"
    case.mkdir()
    temporary = case / "private-temp"
    temporary.mkdir()
    exe = compile_script("synthetic-over-capacity-option", ROOT / "tests/release/fixtures/windows-installer-contract.nsi", [
        f"/DEVIDENCE_ROOT={case}", f"/DCONTRACT_INCLUDE={ROOT / 'tools/release/windows-test-installer-contract.nsh'}"])
    oversized = str(case / "never-created-") + "a" * 1100
    fresh.run_step(case, "synthetic-over-capacity-option", [str(exe), f"/DIAGNOSTIC={oversized}"], {0},
                   temporary_directory=temporary)
    parser = configparser.ConfigParser(interpolation=None)
    parser.read(case / "fixture-results.ini", encoding="utf-16")
    assert parser["fixture"]["status"] == "passed"
    assert parser["diagnostic"]["parsed_option_length"] == "0"
    assert not list(case.glob("never-created-*"))
