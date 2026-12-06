from __future__ import annotations

from io import BytesIO
import json
from pathlib import Path
import subprocess
import sys

from PIL import Image
import pytest

from core import conversation_image_codec_cli as codec_cli
from core.conversation_image_codec import PreparedImage, prepare_image


def image_bytes(size=(800, 400)) -> bytes:
    output = BytesIO()
    Image.new("RGBA", size, (25, 100, 160, 128)).save(output, format="PNG")
    return output.getvalue()


def test_one_shot_entry_prepares_image_without_importing_beichen(tmp_path: Path) -> None:
    data = image_bytes()
    (tmp_path / "input").write_bytes(data)
    root = Path(__file__).resolve().parents[1]
    program = """
import importlib.abc, runpy, sys
class NoHub(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path, target=None):
        if fullname == 'core.beichen_hub' or fullname.startswith('core.beichen_hub.'):
            raise AssertionError('codec imported Beichen')
sys.meta_path.insert(0, NoHub())
sys.argv = [sys.argv[1], '--conversation-image-codec', '--directory', sys.argv[2]]
runpy.run_path(sys.argv[0], run_name='__main__')
"""
    result = subprocess.run(
        [sys.executable, "-c", program, str(root / "tools/sidecar/beichen-sidecar-entry.py"), str(tmp_path)],
        cwd=root, capture_output=True, text=True, timeout=30, check=False,
    )
    assert result.returncode == 0, result.stderr
    payload = json.loads(result.stdout)
    assert payload["version"] == 1
    assert payload["original"]["size_bytes"] == len(data)
    assert payload["small"]["mime_type"] == "image/png"
    assert payload["small"]["width"] <= 512
    assert payload["small"]["animated"] is False
    assert (tmp_path / "input").read_bytes() == data
    assert (tmp_path / "small").stat().st_size == payload["small"]["size_bytes"]


def test_codec_failure_retains_original_without_silent_send_variant(tmp_path: Path, monkeypatch) -> None:
    data = image_bytes((8, 8))
    (tmp_path / "input").write_bytes(data)
    original = prepare_image(data).original_metadata
    monkeypatch.setattr(codec_cli, "prepare_image", lambda value: PreparedImage(value, original, None, None, "small_encode_failed"))
    result = codec_cli.prepare_directory(tmp_path)
    assert result["small"] is None
    assert result["small_error"] == "small_encode_failed"
    assert not (tmp_path / "small").exists()
    assert (tmp_path / "input").read_bytes() == data


def test_codec_writes_only_fixed_new_output_and_rejects_invalid_source(tmp_path: Path) -> None:
    (tmp_path / "input").write_bytes(image_bytes((8, 8)))
    (tmp_path / "small").write_bytes(b"existing")
    with pytest.raises(FileExistsError):
        codec_cli.prepare_directory(tmp_path)
    assert (tmp_path / "small").read_bytes() == b"existing"
    with pytest.raises(ValueError, match="image_directory_invalid"):
        codec_cli.prepare_directory(Path("relative-directory"))
    (tmp_path / "input").write_bytes(b"not an image")
    with pytest.raises(ValueError, match="image_decode_failed"):
        codec_cli.prepare_directory(tmp_path)


def test_ai_import_path_retains_shared_codec_identity() -> None:
    from core.beichen_hub.memes.images import PreparedImage as LegacyPreparedImage
    from core.beichen_hub.memes.images import prepare_image as legacy_prepare_image

    assert LegacyPreparedImage is PreparedImage
    assert legacy_prepare_image is prepare_image
