"""Validate native checkpoints in the separate runtime; never convert or infer."""
from __future__ import annotations

import argparse
import importlib.util
import json
import os
from pathlib import Path
import re
import sys
import traceback


def _progress(job: Path, phase: str):
    temporary = job / "progress.tmp"
    temporary.write_text(json.dumps({"phase": phase}), encoding="utf-8")
    os.replace(temporary, job / "progress.json")
    print("SOVITS_PHASE " + phase, file=sys.stderr, flush=True)


def _guards():
    path = Path(__file__).resolve().parents[1] / "llm_core/local_deploy/sovits_worker.py"
    spec = importlib.util.spec_from_file_location("sovits_owned_native_guards", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _json(path: Path, bound: int = 65536):
    if path.stat().st_size > bound:
        raise ValueError("model.prepare_metadata_invalid")
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict) or "auto_map" in value:
        raise ValueError("model.prepare_metadata_invalid")
    return value


def validate_package(root: Path, runtime: Path, environment=None):
    guards = _guards()
    if environment is not None:
        guards.configure_managed_windows_import_paths(runtime, environment)
    installed = _json(guards.runtime_file(runtime, "runtime.json"), 1024 * 1024)
    if installed.get("schema_version") != 2 or installed.get("backend") != "minimal_native":
        raise ValueError("model.inference_runtime_incompatible")
    manifest = _json(guards.runtime_file(root, "voice.json"))
    if (manifest.get("schema_version") != 2 or manifest.get("backend") != "minimal_native"
            or manifest.get("model_version") != "v2ProPlus"
            or manifest.get("weights") != {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"}):
        raise ValueError("model.package_version_unsupported")
    import torch
    weights = guards.native_weights_module()
    weights.safe_torch_version(torch.__version__)
    expected_torch = environment["torch_version"] if environment is not None else installed.get("torch_version")
    if expected_torch != torch.__version__:
        raise ValueError("model.inference_runtime_incompatible")
    torch.set_num_threads(4)
    gpt = weights.checkpoint(weights.read_weights(torch, guards.runtime_file(root, "GPT.ckpt")), torch)
    sovits = weights.checkpoint(weights.read_weights(torch, guards.runtime_file(root, "SoVITS.pth"), sovits=True), torch)
    weights.validate_pair(gpt, sovits)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=("validate",))
    parser.add_argument("root", type=Path)
    parser.add_argument("job", type=Path)
    for name in ("managed-python", "managed-site-packages", "managed-base-root", "managed-torch-version"):
        parser.add_argument("--" + name)
    args = parser.parse_args()
    def offline_guard(event, values):
        if event in {"socket.connect", "socket.getaddrinfo"}:
            raise ValueError("model.prepare_network_disabled")
    sys.addaudithook(offline_guard)
    os.environ.update(HF_HUB_OFFLINE="1", TRANSFORMERS_OFFLINE="1")
    args.root.resolve(strict=True)
    job = args.job.resolve(strict=True)
    result = {"ok": False, "code": "model.prepare_failed"}
    try:
        values = [args.managed_python, args.managed_site_packages, args.managed_base_root, args.managed_torch_version]
        if any(value is not None for value in values) and not all(isinstance(value, str) and value and "\0" not in value for value in values):
            raise ValueError("model.inference_runtime_incompatible")
        environment = (dict(zip(("python_executable", "site_packages", "base_root", "torch_version"), values))
                       if all(value is not None for value in values) else None)
        _progress(job, "checking_weights")
        validate_package(job / "package", args.root.resolve(strict=True), environment)
        result = {"ok": True, "backend": "minimal_native", "inference_verified": False}
    except Exception as error:
        reason = str(error)
        if re.fullmatch(r"model\.[a-z_]+", reason):
            result["code"] = reason
        elif reason in {"native_weights_rejected", "native_pair_incompatible", "runtime_version_mismatch"}:
            result["code"] = "model." + reason
        diagnostic = "".join(traceback.TracebackException.from_exception(
            error, limit=12, capture_locals=False).format(chain=False))
        print(diagnostic[-16384:], file=sys.stderr, flush=True)
    (job / "result.json").write_text(json.dumps(result), encoding="utf-8")
    return 0 if result["ok"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
