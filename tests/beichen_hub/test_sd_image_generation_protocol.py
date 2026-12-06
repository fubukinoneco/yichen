import base64
from pathlib import Path

from core.beichen_hub.sequence_protocol.sd_image_generation.qq_send_image import (
    run,
)


def test_qq_send_image_writes_base64_images_to_files(
    tmp_path,
    monkeypatch,
) -> None:
    monkeypatch.chdir(tmp_path)
    image_b64 = base64.b64encode(b"\x89PNG\r\n\x1a\nminimal").decode("ascii")

    result = run(images=[image_b64])

    assert result["success"] is True
    assert result["image_count"] == 1
    assert "_images_base64" not in result
    assert result["delivered_attachment_count"] == 1
    assert "image_files" not in result
    assert "onebot_segments" not in result
    image_path = Path(result["_response_attachments"][0]["locators"][0]["value"])
    assert image_path.exists()
    assert result["_response_attachments"][0]["media_type"] == "image"
    assert result["_response_attachments"][0]["locators"] == [
        {
            "kind": "local_path",
            "value": str(image_path.resolve()),
            "temporary": True,
        }
    ]


def test_qq_send_image_uses_runtime_artifact_root(tmp_path) -> None:
    image_b64 = base64.b64encode(b"\x89PNG\r\n\x1a\nminimal").decode("ascii")
    artifact_root = tmp_path / "person" / "artifacts"

    result = run(
        images=[image_b64],
        _runtime_artifact_dir=str(artifact_root),
    )

    generated = Path(result["_response_attachments"][0]["locators"][0]["value"])
    assert generated.parent == artifact_root.resolve()
    assert generated.is_file()


def test_qq_send_image_reads_direct_generation_from_health_fallback_node(
    tmp_path,
) -> None:
    image_b64 = base64.b64encode(b"\x89PNG\r\n\x1a\nfallback").decode("ascii")

    result = run(
        health_fallback={"_images_base64": [image_b64]},
        _runtime_artifact_dir=str(tmp_path),
    )

    assert result["success"] is True
    assert result["delivered_attachment_count"] == 1
    generated = Path(result["_response_attachments"][0]["locators"][0]["value"])
    assert generated.read_bytes().startswith(b"\x89PNG\r\n\x1a\n")
