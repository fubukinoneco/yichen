"""Actual create-only internal EXE installation; never starts the application."""
from __future__ import annotations

import argparse
import configparser
import os
from pathlib import Path
import re
import subprocess
from datetime import datetime, timezone

from release_source_inputs import ROOT, digest_file, plain, read_json, write_new_json
from installer_cpu_companion import companion_binding, cpu_readiness


DIAGNOSTIC_SCHEMA_VERSION = 1
DIAGNOSTIC_LIMIT = 131072
DIAGNOSTIC_TOKEN = re.compile(r"[a-z0-9_.-]{0,128}")


class StepObservationFailure(ValueError):
    """Keep the already recorded natural child result when an observation fails."""

    def __init__(self, code: str, step: dict):
        super().__init__(code)
        self.step = step


def read_installer_diagnostic(path: Path, *, expected_pid: int, expected_exit: int,
                              expected_mode: str = "fresh", pinned_raw: bytes | None = None) -> dict:
    """Bounded, strict side evidence, never an installation verdict or receipt."""
    try:
        if pinned_raw is None:
            path = plain(path.absolute())
            with path.open("rb") as stream:
                raw = stream.read(DIAGNOSTIC_LIMIT + 1)
        else:
            raw = pinned_raw
        if not raw.startswith(b"\xff\xfe") or len(raw) > DIAGNOSTIC_LIMIT:
            raise ValueError("encoding_or_size")
        text = raw[2:].decode("utf-16-le")
        # Treat DEFAULT as an ordinary section, including when it has no fields.
        parser = configparser.ConfigParser(interpolation=None, strict=True, empty_lines_in_values=False,
                                           default_section="")
        parser.optionxform = str
        parser.read_string(text)
        if parser.defaults():
            raise ValueError("default_fields")
        header = dict(parser["diagnostic"])
        if header != {"schema_version": "1", "pid": str(expected_pid), "evidence_role": "observation_only"}:
            raise ValueError("header_binding")
        final = dict(parser["final"])
        count = final.get("event_count", "")
        if not re.fullmatch(r"[1-9][0-9]{0,2}", count) or int(count) > 128:
            raise ValueError("event_count")
        if final != {"business_exit": str(expected_exit), "event_count": count, "complete": "true"}:
            raise ValueError("final_binding")
        sections = ["diagnostic", *(f"event_{number}" for number in range(1, int(count) + 1)), "final"]
        if parser.sections() != sections:
            raise ValueError("event_sequence")
        events = []
        for section in sections[1:-1]:
            event = dict(parser[section])
            declined_retention = event == {"stage": "update_retention_consent", "status": "cancelled", "mode": "update",
                                           "helper_exit": "", "error_code": "installer.retention_confirmation_declined",
                                           "code_source": "wrapper"}
            if (set(event) != {"stage", "status", "mode", "helper_exit", "error_code", "code_source"}
                    or any(DIAGNOSTIC_TOKEN.fullmatch(value) is None for value in event.values())
                    or not event["stage"] or event["mode"] not in {"fresh", "update"}
                    or (event["status"] not in {"started", "passed", "failed", "observed", "exists", "unproved"}
                        and not (expected_mode == "update" and declined_retention))
                    or event["code_source"] not in {"none", "wrapper", "helper", "unclassified"}
                    or (event["helper_exit"] and re.fullmatch(r"-?[0-9]{1,10}|error|timeout", event["helper_exit"]) is None)):
                raise ValueError("event_fields")
            events.append(event)
        if events[-1]["mode"] != expected_mode:
            raise ValueError("final_mode_binding")
        return {"schema_version": 1, "path": str(path), "pid": expected_pid, "business_exit": expected_exit,
                "evidence_role": "observation_only", "events": events, "complete": True}
    except (OSError, ValueError, KeyError, UnicodeError, configparser.Error) as error:
        # Neither parser exceptions nor arbitrary helper text are public error details.
        raise ValueError("release.installer_diagnostic_unproved") from error


def owned(path: Path, area: str) -> Path:
    path = plain(path.absolute())
    if not path.is_relative_to(ROOT / area) or path == ROOT / area:
        raise ValueError("release.path_outside_owned_root")
    return path


def temporary_root(path: Path) -> Path:
    root = plain(path.absolute()).resolve()
    parent = plain(Path.home() / "AppData/Local/Temp").resolve()
    if (os.name != "nt" or root.parent != parent or not parent.is_dir()
            or (root.exists() and not root.is_dir())):
        raise ValueError("release.explicit_user_temporary_child_required")
    return root


def run_step(root: Path, label: str, arguments: list[str], allowed: set[int], *, temporary_directory: Path | None = None,
             diagnostic_path: Path | None = None, diagnostic_observations: list | None = None):
    environment = os.environ.copy()
    for key in list(environment):
        if key == "YICHEN_DATA_ROOT" or key.startswith(("YICHEN_TEMPORARY_AUTH", "YICHEN_DEV_")):
            environment.pop(key)
    if temporary_directory is not None:
        environment["TEMP"] = str(temporary_directory)
        environment["TMP"] = str(temporary_directory)
    started = datetime.now(timezone.utc).isoformat()
    with (root / f"{label}.stdout.log").open("xb") as stdout, (root / f"{label}.stderr.log").open("xb") as stderr:
        process = subprocess.Popen(arguments, cwd=ROOT, env=environment, stdin=subprocess.DEVNULL,
            stdout=stdout, stderr=stderr, close_fds=True, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        write_new_json(root / f"{label}.started.json", {"pid": process.pid, "started_at_utc": started})
        code = process.wait()  # Direct child only; there is no stream EOF or helper kill timeout.
        row = {"name": label, "pid": process.pid, "started_at_utc": started,
               "exited_at_utc": datetime.now(timezone.utc).isoformat(), "natural_exit_code": code}
        write_new_json(root / f"{label}.exit.json", row)
    diagnostic_failure = None
    if diagnostic_path is not None:
        observation = {"name": label, "path": str(diagnostic_path), "status": "unproved"}
        try:
            observation.update(read_installer_diagnostic(diagnostic_path, expected_pid=process.pid, expected_exit=code))
            observation["status"] = "observed"
        except ValueError as error:
            diagnostic_failure = error
            observation["code"] = "release.installer_diagnostic_unproved"
        if diagnostic_observations is not None:
            diagnostic_observations.append(observation)
    if code not in allowed:
        raise StepObservationFailure(f"release.actual_step_failed:{label}:{code}", row)
    if diagnostic_failure is not None:
        raise StepObservationFailure("release.installer_diagnostic_unproved", row) from diagnostic_failure
    return row


def execute(candidate: Path, installer: Path, evidence: Path, external_temporary_root: Path | None = None, *,
            installer_diagnostics: bool = False):
    if os.name != "nt":
        raise ValueError("release.windows_required")
    candidate, installer, evidence = owned(candidate, "build"), owned(installer, "build"), owned(evidence, ".validation")
    manifest = read_json(candidate / "yichen-release-manifest.json")
    compiled = read_json(Path(str(installer) + ".json"))
    role = manifest.get("release_role")
    if (manifest.get("package_profile") != "internal" or manifest.get("release_channel") != "internal"
            or role not in {"baseline", "update"} or manifest.get("temporary_auth_bypass_capable") is not False):
        raise ValueError("release.fresh_internal_release_required")
    if (compiled.get("build_id") != manifest.get("build_id") or compiled.get("fresh_only") is not (role == "baseline")
            or compiled.get("release_role") != role or compiled.get("package_profile") != "internal"
            or compiled.get("status") != "compiled_not_runtime_accepted" or digest_file(installer) != compiled.get("sha256")
            or Path(compiled["source_root"]).resolve() != candidate.resolve() or Path(compiled["output"]).resolve() != installer.resolve()):
        raise ValueError("release.installer_binding_invalid")
    if (candidate / "data").exists():
        raise ValueError("release.source_data_not_allowed")
    manifest_sha256 = digest_file(candidate / "yichen-release-manifest.json")
    protocol = (manifest.get("activation") or {}).get("startup_protocol", 1)
    archive = compiled.get("program_archive")
    if protocol == 2:
        if (compiled.get("startup_protocol") != 2 or compiled.get("cpu_data_companion") is not None
                or not isinstance(archive, dict) or archive.get("status") != "sealed_catalog_layout_admitted"
                or archive.get("build_id") != manifest.get("build_id") or archive.get("version") != manifest.get("version")
                or archive.get("manifest_sha256") != manifest_sha256
                or not isinstance(archive.get("descriptor_sha256"), str)
                or not re.fullmatch(r"[0-9a-f]{64}", archive["descriptor_sha256"])
                or Path(archive["archive_root"]).resolve() != installer.parent.resolve()):
            raise ValueError("release.installer_program_archive_binding_invalid")
    elif protocol != 1 or compiled.get("startup_protocol", 1) != 1 or archive is not None:
        raise ValueError("release.installer_program_archive_binding_invalid")
    companion = companion_binding(compiled, installer, manifest)
    runtime = temporary_root(external_temporary_root) if external_temporary_root is not None else None
    if runtime is not None:
        runtime.mkdir(exist_ok=True)
    evidence.mkdir()
    target = runtime / "installed-release" if runtime is not None else evidence / "installed-baseline"
    if target.exists() or target.is_symlink():
        raise ValueError("release.fresh_target_already_exists")
    report = {"schema_version": 1, "kind": "internal_release_fresh_acceptance", "status": "running",
              "candidate": str(candidate), "installer": str(installer), "installed_program": str(target),
              "release_role": role, "temporary_root": str(runtime) if runtime is not None else None,
              "build_id": manifest["build_id"], "manifest_sha256": manifest_sha256,
              "installer_sha256": compiled["sha256"], "steps": [], "application_starts": 0,
              "old_data_inherited": False, "automatic_retries": 0, "owner_readback": "separate_native_gate"}
    diagnostic_version = compiled.get("installer_diagnostic_schema_version")
    diagnostic_supported = type(diagnostic_version) is int and diagnostic_version == DIAGNOSTIC_SCHEMA_VERSION
    report["installer_diagnostics"] = {"requested": installer_diagnostics, "supported": diagnostic_supported,
        "status": "requested" if installer_diagnostics else "not_requested" if diagnostic_supported else "legacy_unsupported",
        "schema_version": diagnostic_version, "observations": []}
    if companion is not None:
        report["cpu_data_companion"] = companion
    if protocol == 2:
        report["startup_protocol"] = protocol
        report["program_archive_descriptor_sha256"] = archive["descriptor_sha256"]
    try:
        if installer_diagnostics and not diagnostic_supported:
            raise ValueError("release.installer_diagnostics_unsupported")
        temporary_directory = runtime.parent if runtime is not None else None

        def wrapper_step(label: str, allowed: set[int]):
            diagnostic = plain(evidence / f"{label}.installer-diagnostic.ini") if installer_diagnostics else None
            arguments = [str(installer), "/S"]
            if diagnostic is not None:
                if diagnostic.exists() or len(str(diagnostic)) > 768:
                    raise ValueError("release.installer_diagnostic_destination_invalid")
                arguments.append(f"/DIAGNOSTIC={diagnostic}")
            arguments.append(f"/D={target}")  # NSIS /D must remain last, including when it contains spaces.
            row = run_step(evidence, label, arguments, allowed, temporary_directory=temporary_directory,
                diagnostic_path=diagnostic, diagnostic_observations=report["installer_diagnostics"]["observations"])
            if diagnostic is not None and label == "existing-target-refusal":
                events = report["installer_diagnostics"]["observations"][-1]["events"]
                if not any(event["stage"] == "fresh_target_probe" and event["status"] == "failed"
                           and event["error_code"] == "installer.target_exists" and event["code_source"] == "wrapper"
                           for event in events):
                    raise StepObservationFailure("release.existing_target_refusal_unproved", row)
            return row

        report["steps"].append(wrapper_step("fresh-install", {0}))
        if digest_file(target / "yichen-release-manifest.json") != report["manifest_sha256"] or (target / "data").exists():
            raise ValueError("release.actual_fresh_binding_changed")
        report["steps"].append(wrapper_step("existing-target-refusal", {2}))
        detached_models = any(row.get("path") == "runtime/maintenance/builtin-model-assets.json"
                              for row in manifest.get("program_files", ()))
        verify = [str(target / "runtime/maintenance/yichen-updater.exe"), "verify", str(target)]
        if detached_models:
            verify.append("--fresh-install")
        report["steps"].append(run_step(evidence, "installed-inventory", verify, {0},
            temporary_directory=temporary_directory))
        if companion is not None:
            dependencies = [str(target / "runtime/maintenance/yichen-updater.exe"),
                            "check-dependencies", str(target), "cpu", "--json"]
            if detached_models:
                dependencies.append("--installed")
            report["steps"].append(run_step(evidence, "cpu-required-files", dependencies, {0},
                temporary_directory=temporary_directory))
            report["cpu_dependency_readiness"] = cpu_readiness(read_json(evidence / "cpu-required-files.stdout.log"), companion)
        report["status"] = "passed"
        if installer_diagnostics:
            report["installer_diagnostics"]["status"] = "observed"
    except Exception as error:
        if isinstance(error, StepObservationFailure):
            report["steps"].append(error.step)
        report["status"] = "HOLD_failed_or_unknown_no_replay"
        if installer_diagnostics:
            report["installer_diagnostics"]["status"] = "not_accepted"
        raise
    finally:
        write_new_json(evidence / "receipt.json", report)
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-root", type=Path, required=True)
    parser.add_argument("--installer", type=Path, required=True)
    parser.add_argument("--evidence-root", type=Path, required=True)
    parser.add_argument("--temporary-root", type=Path,
                        help="explicit normal user Temp child; install into its new installed-release child, never start an App")
    parser.add_argument("--installer-diagnostics", action="store_true",
                        help="require wrapper diagnostic v1 side evidence in new files under evidence-root; legacy defaults unchanged")
    parser.add_argument("--execute", action="store_true", required=True)
    args = parser.parse_args()
    result = execute(args.candidate_root, args.installer, args.evidence_root, args.temporary_root,
                     installer_diagnostics=args.installer_diagnostics)
    print(result["status"])


if __name__ == "__main__":
    main()
