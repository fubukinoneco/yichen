"""Isolated reviewer package fixtures; no existing binary/model reads or execution."""
from hashlib import sha256
import json
from pathlib import Path

from tools.release.furnace_release_assets import ASSET_SOURCE, FURNACE_MANIFEST, FURNACE_ROOT, MODEL_PATH, canonical_reviewer


ROOT = Path(__file__).resolve().parents[3]


def put(root: Path, path: str, raw: bytes) -> dict:
    target = root / path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(raw)
    return {"path": path, "size_bytes": len(raw), "sha256": sha256(raw).hexdigest()}


def stage_reviewer(authority: Path, candidate: Path) -> dict[str, list[dict]]:
    payload = json.loads((ROOT / ASSET_SOURCE).read_bytes())
    runtime = payload["runtime"]
    runtime["directory"] = "runtime/llama.cpp-fixture-win-cpu-x64"
    runtime["files"] = []
    payload["notices"] = []
    for prefix, names, members in (
        (runtime["directory"], ("llama-server.exe", "llama.dll", "ggml.dll"), runtime["files"]),
        ("", ("THIRD_PARTY_NOTICES.md", "licenses/llama.cpp-MIT.txt", "licenses/Qwen3.5-Apache-2.0.txt"), payload["notices"]),
    ):
        for name in names:
            raw = ("inert reviewer fixture: " + name).encode()
            row = put(candidate, "/".join(part for part in (FURNACE_ROOT, prefix, name) if part), raw)
            members.append({"path": name, "size": row["size_bytes"], "sha256": row["sha256"]})
    weight = put(candidate, MODEL_PATH, b"GGUF inert test fixture")
    payload["models"][0]["file"].update(size=weight["size_bytes"], sha256=weight["sha256"])
    raw_manifest = json.dumps(payload).encode()
    put(authority, ASSET_SOURCE, raw_manifest)
    put(candidate, FURNACE_MANIFEST, raw_manifest)
    _, locks = canonical_reviewer(authority)
    beichen = {"schema_version": 1, "runtime_id": "beichen-sidecar", "runtime_version": "0.1.9",
               "platform": "windows-x86_64", "files": [
                   {"path": row["path"].split("/", 2)[2], "length": row["size_bytes"], "sha256": row["sha256"]}
                   for row in locks["llama-runtime"]]}
    workbench = {"schema_version": 1, "runtime_id": "llm-workbench-sidecar", "runtime_version": "0.2.0",
                 "platform": "windows-x86_64", "files": []}
    for receipt in (beichen, workbench):
        put(candidate, f"runtime/{receipt['runtime_id']}-manifest.json", json.dumps(receipt).encode())
    return locks
