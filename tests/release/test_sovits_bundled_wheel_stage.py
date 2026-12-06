"""Exercise the packaging boundary with inert ZIP fixtures, not a live install."""
from __future__ import annotations

import hashlib
import importlib
import json
from pathlib import Path
from types import SimpleNamespace
from zipfile import ZipFile

import pytest


ROOT = Path(__file__).resolve().parents[2]


def identity(data):
    return len(data), hashlib.sha256(data).hexdigest()


@pytest.fixture
def inputs(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "tools/release"))
    tool = importlib.import_module("stage_sovits_bundled_wheels")
    lock = json.loads((ROOT / "assets/maintenance/dependencies.json").read_bytes())
    wheelhouse = tmp_path / "external publisher input" / "wheelhouse"
    wheelhouse.mkdir(parents=True)
    root = tmp_path / "candidate"
    maintenance = root / "runtime/maintenance"
    maintenance.mkdir(parents=True)
    lock_path = tmp_path / "dependencies.json"
    pins, notices, payload = {}, {}, {}
    shared = next(row for row in lock["families"] if row["family"] == "shared-gpu")
    for row in shared["wheels"]:
        artifact = row["artifact"]
        if not artifact.get("bundled"):
            continue
        name = row["distribution"]
        filename, dist_info = tool.wheel_identity(name)
        path = wheelhouse / filename
        notices[name] = {}
        with ZipFile(path, "x") as wheel:
            for member in tool.NOTICE_PINS[name]:
                data = f"Synthetic {name} {member}, no upstream bytes".encode("ascii")
                notices[name][member] = identity(data)
                payload[f"{tool.NOTICES}/{name}/{member}"] = data
                wheel.writestr(f"{dist_info}/licenses/{member}", data)
        data = path.read_bytes()
        payload[f"{tool.WHEELHOUSE}/{filename}"] = data
        pins[name] = size, digest = identity(data)
        artifact.update(size_bytes=size, sha256=digest)
    monkeypatch.setattr(tool, "BUNDLED_WHEEL_PINS", pins)
    monkeypatch.setattr(tool, "NOTICE_PINS", notices)
    lock_path.write_text(json.dumps(lock), encoding="utf-8")
    return SimpleNamespace(tool=tool, lock=lock, lock_path=lock_path, root=root, maintenance=maintenance,
                           wheelhouse=wheelhouse, payload=payload)


def test_stage_copies_only_three_pinned_wheels_and_original_notice_members(inputs):
    tool = inputs.tool
    tool.stage(inputs.lock_path, inputs.maintenance, inputs.wheelhouse)
    assert {path.relative_to(inputs.maintenance).as_posix(): path.read_bytes()
            for path in inputs.maintenance.rglob("*") if path.is_file()} == inputs.payload
    assert len(inputs.payload) == 7
    with pytest.raises(ValueError, match="refusing to overwrite"):
        tool.stage(inputs.lock_path, inputs.maintenance, inputs.wheelhouse)


@pytest.mark.parametrize("failure,message", [
    ("extra", "exactly the three reviewed files"), ("missing", "exactly the three reviewed files"),
    ("tampered", "pinned input mismatch"), ("notice", "bundled notice mismatch"),
    ("wrong_pin", "only the exact reviewed compatibility wheels"),
])
def test_rejects_unreviewed_inputs_without_staging_any_bytes(inputs, failure, message):
    tool = inputs.tool
    filename = tool.wheel_identity("g2p-en")[0]
    wheel = inputs.wheelhouse / filename
    if failure == "extra":
        (inputs.wheelhouse / "torch-2.10.0+cu128.whl").write_bytes(b"unreviewed vendor")
    elif failure == "missing":
        wheel.unlink()
    elif failure == "tampered":
        wheel.write_bytes(b"x" * wheel.stat().st_size)
    elif failure == "notice":
        size, _ = tool.NOTICE_PINS["g2p-en"]["NOTICE.yichen"]
        tool.NOTICE_PINS["g2p-en"]["NOTICE.yichen"] = size, "0" * 64
    elif failure == "wrong_pin":
        bundled = next(row for family in inputs.lock["families"] for row in family["wheels"] if row["distribution"] == "g2p-en")
        bundled["artifact"]["sha256"] = "0" * 64
        inputs.lock_path.write_text(json.dumps(inputs.lock), encoding="utf-8")
    with pytest.raises(ValueError, match=message):
        tool.stage(inputs.lock_path, inputs.maintenance, inputs.wheelhouse)
    assert not list(inputs.maintenance.iterdir())


def sealed_rows(inputs):
    payload = {**inputs.payload, "dependencies.json": inputs.lock_path.read_bytes()}
    return [{"path": "runtime/maintenance/" + path, "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
            for path, data in payload.items()]


@pytest.mark.parametrize("failure,message", [
    ("none", None), ("missing_notice", "missing sealed"), ("changed_notice", "mismatched sealed"),
    ("extra_wheel", "unexpected or mismatched sealed"), ("duplicate_wheel", "outside its sealed wheelhouse"),
    ("vendor_wheel", "vendor-download-only"), ("cuda", "vendor-download-only"), ("cudnn", "vendor-download-only"),
])
def test_manifest_inventory_binds_local_wheels_and_notices_without_vendor_redistribution(inputs, failure, message):
    rows = sealed_rows(inputs)
    if failure == "missing_notice":
        rows = [row for row in rows if not row["path"].endswith("/NOTICE.yichen")]
    elif failure == "changed_notice":
        next(row for row in rows if row["path"].endswith("/NOTICE.yichen"))["sha256"] = "0" * 64
    elif failure == "extra_wheel":
        rows.append({**rows[0], "path": "runtime/maintenance/sovits-wheels/extra.whl"})
    elif failure == "duplicate_wheel":
        wheel = next(row for row in rows if row["path"].endswith(".whl"))
        rows.append({**wheel, "path": "runtime/extra/" + Path(wheel["path"]).name})
    elif failure in {"vendor_wheel", "cuda", "cudnn"}:
        vendor = next(row["artifact"]["name"] for family in inputs.lock["families"] for row in family["wheels"] if row["distribution"] == "torch")
        name = {"vendor_wheel": vendor, "cuda": "cudart64_12.dll", "cudnn": "cudnn64_9.dll"}[failure]
        rows.append({**rows[0], "path": "runtime/extra/" + name})
    manifest = inputs.root / "yichen-release-manifest.json"
    manifest.write_text(json.dumps({"schema_version": 2, "program_files": rows}), encoding="utf-8")
    if message is None:
        inputs.tool.verify_manifest(inputs.lock_path, manifest)
    else:
        with pytest.raises(ValueError, match=message):
            inputs.tool.verify_manifest(inputs.lock_path, manifest)
