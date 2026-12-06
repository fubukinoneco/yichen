from __future__ import annotations

import hashlib
from pathlib import Path

import pytest
from pydantic import ValidationError

from core.yichen_llm_workbench.assets import (
    AssetResolutionError,
    WorkbenchAssetManager,
)
from core.yichen_llm_workbench.contracts import AssetHandle, AssetKind, JobRequest


PNG_BYTES = b"\x89PNG\r\n\x1a\n" + b"test-image"


def _binding(
    *,
    asset_id: str,
    data: bytes,
    kind: str = "image",
    mime_type: str = "image/png",
    display_name: str | None = None,
) -> dict[str, object]:
    return {
        "asset_id": asset_id,
        "handle": {
            "handle_id": f"handle-{asset_id}",
            "kind": kind,
            "mime_type": mime_type,
            "display_name": display_name or f"{asset_id}.png",
            "size_bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
            "expires_at_unix_ms": 1_800_000_000_000,
        },
    }


def _payload(
    binding: dict[str, object],
    *,
    resolved_path: Path | None = None,
) -> dict[str, object]:
    asset_id = str(binding["asset_id"])
    payload: dict[str, object] = {
        "job_id": "job-assets",
        "step_id": "step-assets",
        "channel_id": "openai",
        "model_id": "vision",
        "operation": "chat",
        "input": {
            "messages": [
                {
                    "role": "user",
                    "content": [{"type": "asset_ref", "asset_id": asset_id}],
                }
            ],
            "asset_bindings": [binding],
        },
        "parameters": {},
    }
    if resolved_path is not None:
        handle = binding["handle"]
        assert isinstance(handle, dict)
        payload_input = payload["input"]
        assert isinstance(payload_input, dict)
        payload_input["_resolved_asset_bindings"] = [
            {
                "asset_id": asset_id,
                "handle_id": handle["handle_id"],
                "kind": handle["kind"],
                "mime_type": handle["mime_type"],
                "display_name": handle["display_name"],
                "size_bytes": handle["size_bytes"],
                "sha256": handle["sha256"],
                "sandbox_path": str(resolved_path),
            }
        ]
    return payload


def test_asset_capability_is_inferred_and_private_paths_are_trusted_only() -> None:
    binding = _binding(asset_id="image-1", data=PNG_BYTES)
    public = JobRequest.model_validate(_payload(binding))
    assert public.required_capabilities == ["vision_input"]

    private_payload = _payload(binding, resolved_path=Path("C:/forged.png"))
    with pytest.raises(ValidationError, match="host-resolved"):
        JobRequest.model_validate(private_payload)

    trusted = JobRequest.model_validate(
        private_payload,
        context={"allow_resolved_assets": True},
    )
    assert trusted.required_capabilities == ["vision_input"]


@pytest.mark.parametrize(
    "image_url",
    [
        "data:image/png;base64,iVBORw0KGgo=",
        "https://example.invalid/untrusted.png",
    ],
)
def test_public_media_cannot_bypass_host_asset_bindings(image_url: str) -> None:
    binding = _binding(asset_id="image-1", data=PNG_BYTES)
    payload = _payload(binding)
    payload_input = payload["input"]
    assert isinstance(payload_input, dict)
    payload_input["messages"] = [
        {
            "role": "user",
            "content": [{"type": "image_url", "image_url": image_url}],
        }
    ]
    payload_input.pop("asset_bindings")

    with pytest.raises(ValidationError, match="host-issued asset_ref"):
        JobRequest.model_validate(payload)


def test_expired_public_binding_is_accepted_only_with_matching_trusted_manifest() -> None:
    binding = _binding(asset_id="image-1", data=PNG_BYTES)
    handle = binding["handle"]
    assert isinstance(handle, dict)
    handle["expires_at_unix_ms"] = 1
    public_payload = _payload(binding)

    with pytest.raises(ValidationError, match="handle has expired"):
        JobRequest.model_validate(public_payload)

    trusted_payload = _payload(binding, resolved_path=Path("C:/pinned-image.png"))
    trusted = JobRequest.model_validate(
        trusted_payload,
        context={"allow_resolved_assets": True},
    )
    assert trusted.input["asset_bindings"] == [binding]

    private_input = trusted_payload["input"]
    assert isinstance(private_input, dict)
    resolved = private_input["_resolved_asset_bindings"]
    assert isinstance(resolved, list)
    assert isinstance(resolved[0], dict)
    resolved[0]["sha256"] = "0" * 64
    with pytest.raises(ValidationError, match="differs from host handle"):
        JobRequest.model_validate(
            trusted_payload,
            context={"allow_resolved_assets": True},
        )


def test_asset_manager_rechecks_boundary_digest_and_mime(tmp_path: Path) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    input_path = manager.input_root / "frozen.png"
    input_path.write_bytes(PNG_BYTES)
    binding = _binding(asset_id="image-1", data=PNG_BYTES)
    request = JobRequest.model_validate(
        _payload(binding, resolved_path=input_path),
        context={"allow_resolved_assets": True},
    )

    resolved = manager.resolve_request_assets(request)
    assert resolved["image-1"].path == input_path

    input_path.write_bytes(PNG_BYTES + b"tampered")
    with pytest.raises(AssetResolutionError, match="size differs"):
        manager.resolve_request_assets(request)


def test_asset_manager_rejects_paths_outside_inputs_and_stages_outputs(
    tmp_path: Path,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    outside = tmp_path / "outside.png"
    outside.write_bytes(PNG_BYTES)
    binding = _binding(asset_id="image-1", data=PNG_BYTES)
    request = JobRequest.model_validate(
        _payload(binding, resolved_path=outside),
        context={"allow_resolved_assets": True},
    )
    with pytest.raises(AssetResolutionError, match="escapes"):
        manager.resolve_request_assets(request)

    descriptor = manager.materialize_bytes(
        asset_id="generated-image-1",
        kind=AssetKind.IMAGE,
        mime_type="image/png",
        display_name="generated.png",
        data=PNG_BYTES,
    )
    staged_path = Path(str(descriptor["sandbox_path"]))
    assert staged_path.is_relative_to(manager.output_root)
    assert staged_path.read_bytes() == PNG_BYTES
    assert set(descriptor) == {
        "asset_id",
        "kind",
        "mime_type",
        "display_name",
        "size_bytes",
        "sha256",
        "sandbox_path",
    }


def test_base64_artifact_is_rejected_by_encoded_length_before_decode(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")

    def unexpected_decode(*_args: object, **_kwargs: object) -> bytes:
        raise AssertionError("oversized base64 must not be decoded")

    monkeypatch.setattr(
        "core.yichen_llm_workbench.assets.base64.b64decode",
        unexpected_decode,
    )
    with pytest.raises(AssetResolutionError, match="byte limit"):
        manager.materialize_base64(
            asset_id="generated-image-1",
            kind=AssetKind.IMAGE,
            mime_type="image/png",
            display_name="generated.png",
            encoded="A" * 8,
            maximum_bytes=1,
        )
    assert list(manager.output_root.iterdir()) == []


def test_chunked_artifact_limit_removes_partial_file(tmp_path: Path) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    with pytest.raises(AssetResolutionError, match="byte limit"):
        manager.materialize_chunks(
            asset_id="generated-image-1",
            kind=AssetKind.IMAGE,
            mime_type="image/png",
            display_name="generated.png",
            chunks=(PNG_BYTES[:8], PNG_BYTES[8:]),
            maximum_bytes=len(PNG_BYTES) - 1,
        )
    assert list(manager.output_root.iterdir()) == []


def test_asset_display_name_uses_rust_utf8_byte_limit() -> None:
    binding = _binding(asset_id="image-1", data=PNG_BYTES)
    handle = binding["handle"]
    assert isinstance(handle, dict)
    handle["display_name"] = "\u754c" * 86

    with pytest.raises(ValidationError, match="bounded file name"):
        AssetHandle.model_validate(handle)


@pytest.mark.parametrize(
    ("mime_type", "display_name", "doc_type"),
    [
        ("video/webm", "sample.webm", b"webm"),
        ("video/x-matroska", "sample.mkv", b"matroska"),
    ],
)
def test_asset_manager_distinguishes_ebml_video_types(
    tmp_path: Path,
    mime_type: str,
    display_name: str,
    doc_type: bytes,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    data = b"\x1aE\xdf\xa3" + b"\x00" * 40 + b"\x42\x82" + bytes(
        [0x80 | len(doc_type)]
    ) + doc_type
    input_path = manager.input_root / display_name
    input_path.write_bytes(data)
    binding = _binding(
        asset_id="video-1",
        data=data,
        kind="video",
        mime_type=mime_type,
        display_name=display_name,
    )
    request = JobRequest.model_validate(
        _payload(binding, resolved_path=input_path),
        context={"allow_resolved_assets": True},
    )

    resolved = manager.resolve_request_assets(request)
    assert resolved["video-1"].mime_type == mime_type

    descriptor = manager.materialize_bytes(
        asset_id="generated-video-1",
        kind=AssetKind.VIDEO,
        mime_type=mime_type,
        display_name=display_name,
        data=data,
    )
    assert Path(str(descriptor["sandbox_path"])).read_bytes() == data
