"""Synthetic review inputs only; no GitHub metadata, network or installed paths."""
from __future__ import annotations

import hashlib
import importlib
import json
from pathlib import Path

import pytest


@pytest.fixture
def tool(monkeypatch, tmp_path):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    module = importlib.import_module("prepare_sovits_managed_lock")
    monkeypatch.setattr(module, "REVIEW_ROOT", tmp_path)
    return module


def write_record(path, value):
    raw = json.dumps(value).encode("utf-8")
    path.write_bytes(raw)
    return hashlib.sha256(raw).hexdigest()


@pytest.fixture
def inputs(tool, tmp_path, monkeypatch):
    names = [*tool.SOURCES, "torch", "torchaudio", "onnxruntime", "flatbuffers", "loguru", "tokenizers", "llvmlite",
             *(f"synthetic-vendor-{i}" for i in range(81))]
    notice_root = tmp_path / "notices"
    rows, notices, pins = [], [], {}
    for i, name in enumerate(names, 1):
        publisher = name in tool.SOURCES
        torch = name in {"torch", "torchaudio"}
        version = tool.SOURCES[name]["version"] if publisher else "2.10.0+cu128" if torch else "1.0"
        wheel = tool.wheel_identity(name)[0] if publisher else f"{name}-{version}-py3-none-any.whl"
        digest = hashlib.sha256(wheel.encode("ascii")).hexdigest()
        size = 2**31 + 1 if name == "torch" else i
        artifact = {"name": wheel, "sha256": digest, "size_bytes": size}
        if publisher:
            pins[name] = (size, digest)
        else:
            artifact["url"] = ("https://download.pytorch.org/whl/cu128/" if torch else
                               "https://files.pythonhosted.org/packages/fixture/") + wheel.replace("+", "%2B")
        original = f"{name}.dist-info/LICENSE"
        followup = name in {"flatbuffers", "loguru", "tokenizers"}
        rows.append({"distribution": name, "version": version, "artifact": artifact, "expanded_wheel_bytes": size * 2,
                     "source_kind": "publisher" if publisher else "official", "local_path": "not a release path",
                     "wheel_notice_members": [] if followup else [original],
                     "license_evidence": {"expression": "MIT" if name != "llvmlite" else None, "declaration": None, "classifiers": []}})
        binding = {"url": "https://raw.githubusercontent.com/fixture/project/tag/LICENSE"} if followup else {"wheel_sha256": digest}
        notices.append({"distribution": name, "original": original, "path": f"{name}/LICENSE", **binding})
    notices.append({"distribution": "python-base", "original": "python/LICENSE.txt", "path": "python-base/LICENSE",
                    "base_archive_sha256": tool.BASE_SHA256})
    for entry in notices:
        path = notice_root / entry["path"]
        path.parent.mkdir(parents=True)
        data = b"synthetic notice evidence, not an actual license"
        path.write_bytes(data)
        entry.update(size_bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
    candidate = {"schema_version": 1, "scope": "offline_shared_sovits_candidate_not_product_lock", "platform": "windows-x86_64",
                 "python_abi": "cp310", "family": "shared-gpu", "admission": "blocked", "blockers": tool.BLOCKERS,
                 "python": {"archive": tool.BASE_ARCHIVE, "executable": tool.BASE_EXECUTABLE,
                            "expanded_size_bytes": tool.BASE_EXPANDED_BYTES},
                 "wheels": rows, "expanded_wheel_bytes": sum(row["expanded_wheel_bytes"] for row in rows)}
    index = {"scope": "original_notice_evidence_not_redistribution_clearance", "files": notices}
    monkeypatch.setattr(tool, "BUNDLED_WHEEL_PINS", pins)
    review = {"schema_version": 1, "publisher_wheel_delivery": tool.BUNDLED_WHEEL_DELIVERY,
              "vendor_runtime_delivery": "official_download_not_redistributed",
              "approved_publisher_wheel_sha256": {tool.wheel_identity(name)[0]: pin[1] for name, pin in pins.items()},
              "python_license": "synthetic base label", "license_overrides": {"llvmlite": "synthetic llvmlite review"},
              "installed_size_bytes": 6 * 2**30}
    return candidate, index, review


def run_prepare(tool, tmp_path, inputs, *, pin_candidate=True):
    candidate, index, review = inputs
    paths = (tmp_path / "candidate.json", tmp_path / "notices/INDEX.json", tmp_path / "review.json",
             tmp_path / "review-output")
    candidate_digest = write_record(paths[0], candidate)
    review["candidate_sha256"] = candidate_digest if pin_candidate else "0" * 64
    review["notice_index_sha256"] = write_record(paths[1], index)
    write_record(paths[2], review)
    return tool.prepare(*paths)


def test_creates_only_native_lock_fields_from_a_reviewed_candidate(tool, tmp_path, inputs):
    receipt = run_prepare(tool, tmp_path, inputs)
    output = tmp_path / "review-output"
    raw = (output / "dependencies.json").read_bytes()
    assert json.loads((output / "receipt.json").read_bytes()) == receipt
    assert receipt["scope"] == "review_candidate_only_not_production_admission_or_bat_acceptance"
    assert receipt["lock_sha256"] == hashlib.sha256(raw).hexdigest()
    lock = json.loads(raw)
    assert set(lock) == {"schema_version", "platform", "families"}
    cpu, shared = lock["families"]
    assert cpu == {"family": "cpu", "admission": "blocked", "blockers": ["legacy_cpu_family_not_a_separate_managed_install"],
                   "supported_program": tool.SUPPORT, "python_abi": "cp310", "consumers": ["sovits"], "python": None,
                   "wheels": [], "installed_size_bytes": None}
    assert shared.keys() == cpu.keys()
    assert shared["family"] == "shared-gpu" and shared["admission"] == "admitted" and shared["blockers"] == []
    assert shared["python"].keys() == {"archive", "executable", "expanded_size_bytes", "license"}
    assert shared["python"]["archive"].keys() == {"name", "url", "size_bytes", "sha256"}
    assert shared["python"]["archive"]["name"] == tool.BASE_NAME
    assert len(shared["wheels"]) == 91
    for source, actual in zip(inputs[0]["wheels"], shared["wheels"], strict=True):
        assert set(actual) == {"distribution", "version", "artifact", "license"}
        assert actual["distribution"] == source["distribution"] and actual["version"] == source["version"]
        name = actual["artifact"]["name"]
        if name in receipt["bundled_wheel_sha256"]:
            assert actual["artifact"] == {**source["artifact"], "bundled": True}
        else:
            assert actual["artifact"] == source["artifact"]
    assert receipt["publisher_wheel_delivery"] == tool.BUNDLED_WHEEL_DELIVERY
    assert receipt["bundled_wheel_sha256"] == inputs[2]["approved_publisher_wheel_sha256"]
    assert b"github_asset_id" not in raw and b"fubukinoneco/yichen" not in raw
    assert b"not a release path" not in raw
    with pytest.raises(ValueError, match="new review directory"):
        run_prepare(tool, tmp_path, inputs)
    assert (output / "dependencies.json").read_bytes() == raw


@pytest.mark.parametrize("field,value", [("publisher_wheel_delivery", "private_release"), ("dependency_tag", "unused"),
                                        ("approved_publisher_wheel_sha256", {}), ("schema_version", 2)])
def test_requires_exact_local_delivery_review(tool, tmp_path, inputs, field, value):
    inputs[2][field] = value
    with pytest.raises(ValueError, match="missing exact publisher, vendor delivery or license review"):
        run_prepare(tool, tmp_path, inputs)
    assert not (tmp_path / "review-output").exists()


@pytest.mark.parametrize("field,value", [("name", "unreviewed.whl"), ("size_bytes", 999), ("sha256", "0" * 64),
                                        ("github_asset_id", 42), ("url", "https://files.pythonhosted.org/pretend.whl")])
def test_rejects_mismatched_bundled_wheel_bindings(tool, tmp_path, inputs, field, value):
    inputs[0]["wheels"][0]["artifact"][field] = value
    with pytest.raises(ValueError, match="differs from the reviewed source variant"):
        run_prepare(tool, tmp_path, inputs)
    assert not (tmp_path / "review-output").exists()


def test_rejects_reclassifying_vendor_wheels_as_bundled(tool, tmp_path, inputs):
    artifact = next(row["artifact"] for row in inputs[0]["wheels"] if row["distribution"] == "torch")
    artifact.pop("url")
    artifact["bundled"] = True
    with pytest.raises(ValueError, match="vendor artifacts must remain public downloads"):
        run_prepare(tool, tmp_path, inputs)
    assert not (tmp_path / "review-output").exists()


def test_rejects_wrong_lock_identity_or_unapproved_local_inputs(tool, tmp_path, inputs):
    candidate, _, review = inputs
    with pytest.raises(ValueError, match="differs from the reviewed bytes"):
        run_prepare(tool, tmp_path, inputs, pin_candidate=False)
    review["vendor_runtime_delivery"] = "redistribute_vendor_wheels"
    with pytest.raises(ValueError, match="missing exact publisher, vendor delivery or license review"):
        run_prepare(tool, tmp_path, inputs)
    review["vendor_runtime_delivery"] = "official_download_not_redistributed"
    review["installed_size_bytes"] = 1
    with pytest.raises(ValueError, match="installed size budget"):
        run_prepare(tool, tmp_path, inputs)
    review["installed_size_bytes"] = 6 * 2**30
    torch = next(row for row in candidate["wheels"] if row["distribution"] == "torch")
    torch["artifact"]["url"] = torch["artifact"]["url"].replace("download.pytorch.org", "example.invalid")
    with pytest.raises(ValueError, match="exact official download descriptor"):
        run_prepare(tool, tmp_path, inputs)
    assert not (tmp_path / "review-output").exists()


def test_requires_license_label_and_matching_notice_bytes(tool, tmp_path, inputs):
    review = inputs[2]
    prior = review["license_overrides"].pop("llvmlite")
    with pytest.raises(ValueError, match="license label for llvmlite"):
        run_prepare(tool, tmp_path, inputs)
    review["license_overrides"]["llvmlite"] = prior
    (tmp_path / "notices/g2p-en/LICENSE").write_bytes(b"tampered")
    with pytest.raises(ValueError, match="pinned input mismatch"):
        run_prepare(tool, tmp_path, inputs)
    assert not (tmp_path / "review-output").exists()
