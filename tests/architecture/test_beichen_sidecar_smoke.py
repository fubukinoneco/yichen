from __future__ import annotations

from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def test_packaged_sidecar_smoke_covers_embed_fail_closed_chat_and_local_speech() -> None:
    source = (ROOT / "tools/verify/smoke-beichen-sidecar-integration.py").read_text(
        encoding="utf-8"
    )

    assert '"frontend.embed_info"' in source
    assert '"conversation.send"' in source
    assert "verify_unconfigured_conversation" in source
    assert '"beichen.model_route_unavailable"' in source
    assert "verify_local_speech" in source
    assert '"sensevoice_zh_int8": ["speech_to_text"]' in source
    assert '"vits_aishell3_zh_int8": ["text_to_speech"]' in source
    assert '"local placeholder response"' not in source
    assert 'environment.pop("PYTHONHOME", None)' in source
    assert 'environment.pop("PYTHONPATH", None)' in source
    assert '"--sidecar-bundle"' in source
    assert "DEFAULT_SIDECAR_BUNDLE" in source
    assert (
        'tempfile.mkdtemp(prefix="beichen-sidecar-smoke-", dir=RUNTIME_STATE)' in source
    )
    assert "runtime_root not in target.parents" in source
    assert "shutil.rmtree(target)" in source


def test_packaged_vision_smoke_cannot_fall_back_to_repo_or_system_python() -> None:
    source = (ROOT / "tools/verify/smoke-beichen-sidecar-integration.py").read_text(
        encoding="utf-8"
    )

    assert '"--vision-control-utility"' in source
    assert '"--list-targets"' in source
    assert 'environment["PATH"] = ""' in source
    assert "cwd=data_root" in source
    assert "not displays" in source
