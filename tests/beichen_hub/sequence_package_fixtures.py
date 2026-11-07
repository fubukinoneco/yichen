"""Synthetic no-channel config; never copy/read production credentials."""
from pathlib import Path

from core.llm_core.contracts import ChannelsConfig, DebugConfig, MediaSettings, RuntimeConfig


def empty_core_config(root: Path) -> Path:
    target = root / "synthetic-core-config"
    target.mkdir(parents=True, exist_ok=True)
    runtime = RuntimeConfig(worker_threads=1, recovery_snapshot_path=str(root / "synthetic-recovery.json"),
        media=MediaSettings(artifact_dir=str(root / "artifacts"), allowed_local_roots=[str(root)]))
    debug = DebugConfig(console=False, jsonl_path=str(root / "synthetic-core.jsonl"))
    for name, model in (("runtime.json", runtime), ("debug.json", debug), ("channels.json", ChannelsConfig(channels=[]))):
        (target / name).write_text(model.model_dump_json(indent=2), encoding="utf-8")
    return target
