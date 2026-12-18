"""Inert gate records for Python contract tests only; they are not native evidence."""
import hashlib
from pathlib import Path

from release_provenance import digest
from release_source_inputs import write_new_json
from verify_internal_maintenance import KIND, LABEL, V2_REQUIRED, V2_SCOPE, _required


def frozen_inputs(content=b"fixture"):
    value = {"schema_version": 1, "scope": "first_party_build_sources_and_locks", "source_revision": "fixture",
             "files": [{"path": "Cargo.lock", "size_bytes": len(content), "sha256": hashlib.sha256(content).hexdigest()}]}
    return {**value, "inputs_sha256": digest(value)}


def stdout_fixture(names=V2_REQUIRED):
    return (f"\nrunning {len(names)} tests\n" + "".join(f"test {name} ... ok\n" for name in names)
            + f"\ntest result: ok. {len(names)} passed; 0 failed; 0 ignored; 0 measured; 100 filtered out; finished in 0.06s\n").encode()


def write_observations(evidence: Path, names=V2_REQUIRED):
    process = {"name": LABEL, "pid": 123, "natural_exit_code": 0,
               "started_at_utc": "2026-11-08T00:00:00+00:00", "exited_at_utc": "2026-11-08T00:00:01+00:00"}
    (evidence / f"{LABEL}.stdout.log").write_bytes(stdout_fixture(names))
    write_new_json(evidence / f"{LABEL}.started.json", {key: process[key] for key in ("pid", "started_at_utc")})
    write_new_json(evidence / f"{LABEL}.exit.json", process)
    return process


def write_inert_receipt(root: Path, frozen):
    evidence = root / ".validation/inert-fixture"
    evidence.mkdir(parents=True)
    names = _required(frozen)
    process = write_observations(evidence, names)
    receipt = evidence / "receipt.json"
    write_new_json(receipt, {"schema_version": 2, "kind": KIND, "status": "passed", "scope": V2_SCOPE,
                             "filesystem": "windows_local_ntfs", "required_tests": list(names),
                             "real_user_data_opened": False, "application_starts": 0, "process": process,
                             "source_inputs_sha256": frozen["inputs_sha256"], "test_count": len(names),
                             "stdout_sha256": hashlib.sha256(stdout_fixture(names)).hexdigest()})
    return receipt


def add_sealed_inputs(candidate: Path, manifest, frozen):
    path = candidate / "release-source-inputs.json"
    write_new_json(path, frozen)
    raw = path.read_bytes()
    manifest["program_files"].append({"path": path.name, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()})
