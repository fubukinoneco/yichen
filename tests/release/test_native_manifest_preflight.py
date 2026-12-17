"""The early manifest gate is deliberately not a payload verification receipt."""

import json
from pathlib import Path
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[2]
STAGER = ROOT / "tools/release/stage-windows-sovits-native-files.ps1"
COMMIT = "6916eb2e9c227aeb28468ce6fa86ad5b17ead532"
RUNNER = "8e914bad2db9844a51e1a27acfbfff3c15698aa6d67a2c70b7946e6416fd2f14"
ASSETS = (
    "common/hubert/config.json", "common/hubert/preprocessor_config.json",
    "common/hubert/pytorch_model.bin", "common/bert/config.json",
    "common/bert/tokenizer.json", "common/bert/pytorch_model.bin",
    "common/sv/pretrained_eres2netv2w24s4ep4.ckpt", "common/g2pw/g2pW.onnx",
    "common/g2pw/config.py", "common/g2pw/bopomofo_to_pinyin_wo_tune_dict.json",
    "common/g2pw/char_bopomofo_dict.json", "common/g2pw/MONOPHONIC_CHARS.txt",
    "common/g2pw/POLYPHONIC_CHARS.txt", "common/language/lid.176.bin",
    "official-base/GPT.ckpt", "official-base/SoVITS.pth", "official-base/voice.json",
)


@pytest.fixture
def source(tmp_path):
    voice = tmp_path / "official-base/voice.json"
    voice.parent.mkdir()
    voice.write_text(json.dumps({
        "schema_version": 2, "backend": "minimal_native", "voice_id": "official-base",
        "model_version": "v2ProPlus", "weights": {"gpt": "GPT.ckpt", "sovits": "SoVITS.pth"},
    }), encoding="utf-8")
    sizes = {"official-base/GPT.ckpt": 155315150, "official-base/SoVITS.pth": 200125741}
    records = [{"path": path, "length": sizes.get(path, 1), "sha256": "0" * 64} for path in ASSETS]
    manifest = {"schema_version": 2, "kind": "assets", "backend": "minimal_native",
                "runtime_id": "gpt-sovits-minimal", "platform": "windows-x86_64",
                "profile": "torch-2.10.0-cpu-native", "upstream_commit": COMMIT,
                "runner_sha256": RUNNER, "redistribution_review": {"status": "unknown", "evidence": []},
                "files": records, "bytes": sum(row["length"] for row in records)}
    (tmp_path / "sovits-native-assets-manifest.json").write_text(json.dumps(manifest), encoding="utf-8")
    return tmp_path


def run(source, *flags):
    return subprocess.run(["pwsh", "-NoProfile", "-NonInteractive", "-File", str(STAGER),
                           "-Kind", "assets", "-SourceRoot", str(source), "-LocalOnly", *flags],
                          capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=30)


def test_manifest_only_does_not_claim_missing_payload_verified(source):
    before = sorted(str(path.relative_to(source)) for path in source.rglob("*"))
    result = run(source, "-ManifestOnly")
    assert result.returncode == 0, result.stderr
    assert "Payload bytes and complete source tree are NOT verified" in result.stdout
    assert sorted(str(path.relative_to(source)) for path in source.rglob("*")) == before
    verified = run(source, "-VerifyOnly")
    assert verified.returncode != 0
    assert "Required plain path is missing" in verified.stderr


@pytest.mark.parametrize("flag", ["-VerifyOnly", "-ResourceRoot"])
def test_manifest_only_rejects_ambiguous_execution_flags(source, flag):
    target = source / "not-created-by-preflight"
    flags = (flag, str(target)) if flag == "-ResourceRoot" else (flag,)
    result = run(source, "-ManifestOnly", *flags)
    assert result.returncode != 0
    assert "read-only contract preflight" in result.stderr
    assert not target.exists()


def test_manifest_only_still_rejects_unapproved_asset_paths(source):
    path = source / "sovits-native-assets-manifest.json"
    manifest = json.loads(path.read_text(encoding="utf-8"))
    manifest["files"].append({"path": "official-base/private.ckpt", "length": 0, "sha256": "0" * 64})
    path.write_text(json.dumps(manifest), encoding="utf-8")
    result = run(source, "-ManifestOnly")
    assert result.returncode != 0
    assert "unapproved model/reference/private voice" in result.stderr


def test_native_manifest_preflight_precedes_all_compilation():
    builder = (ROOT / "tools/release/build-windows-test-candidate.ps1").read_text(encoding="utf-8")
    preflight = builder.index("-SourceRoot $nativeSource -ManifestOnly")
    assert preflight < builder.index("& npm.cmd run frontend:build") < builder.index("& cargo build")
    assert "-ResourceRoot $nativeResourceRoot" in builder
    assert "Internal release candidates are create-only" in builder
