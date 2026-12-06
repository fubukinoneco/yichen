from __future__ import annotations

import hashlib
from pathlib import Path

import pytest

from core.yichen_llm_workbench.assets import WorkbenchAssetManager
from core.yichen_llm_workbench.v2.contracts import (
    ArtifactRef,
    AssetBinding,
    TaskFileBinding,
)
from core.yichen_llm_workbench.v2.provider_media import (
    ManagedProviderInputMaterializer,
    ProviderInputMaterializationError,
    ProviderInputResolveReceipt,
)


class _Resolver:
    def __init__(self, sources: dict[str, Path]) -> None:
        self.sources = sources
        self.requests = []

    def resolve(self, request):
        self.requests.append(request)
        return ProviderInputResolveReceipt(
            public_ref=request.public_ref,
            kind=request.expected_kind,
            media_type=request.expected_media_type,
            size_bytes=request.expected_size_bytes,
            sha256=request.expected_sha256,
            display_name=request.expected_display_name or "managed-input.bin",
            source_path=str(self.sources[request.public_ref].resolve()),
        )


def _write(path: Path, content: bytes) -> tuple[int, str]:
    path.write_bytes(content)
    return len(content), hashlib.sha256(content).hexdigest()


def test_materializes_all_standard_media_with_stable_private_handles(tmp_path: Path) -> None:
    source_root = tmp_path / "source"
    source_root.mkdir()
    image = b"\x89PNG\r\n\x1a\nmanaged-image"
    audio = b"RIFF\x10\x00\x00\x00WAVEmanaged-audio"
    video = b"\x00\x00\x00\x18ftypisommanaged-video"
    document = b"%PDF-1.7\nmanaged-file"
    values = {}
    for public_ref, filename, content in (
        ("task-file:image", "image.png", image),
        ("asset:audio", "audio.wav", audio),
        ("asset:video", "video.mp4", video),
        ("asset:file", "document.pdf", document),
    ):
        path = source_root / filename
        size, sha256 = _write(path, content)
        values[public_ref] = (path, size, sha256)

    manager = WorkbenchAssetManager(tmp_path / "managed-assets")
    materializer = ManagedProviderInputMaterializer(manager)
    resolver = _Resolver({key: value[0] for key, value in values.items()})
    materializer.bind_resolver(resolver)
    task_file = TaskFileBinding(
        file_ref="task-file:image",
        sha256=values["task-file:image"][2],
        media_type="image/png",
        size_bytes=values["task-file:image"][1],
        display_name="image.png",
    )
    assets = tuple(
        AssetBinding(
            asset_ref=public_ref,
            sha256=values[public_ref][2],
            media_type=media_type,
            size_bytes=values[public_ref][1],
        )
        for public_ref, media_type in (
            ("asset:audio", "audio/wav"),
            ("asset:video", "video/mp4"),
            ("asset:file", "application/pdf"),
        )
    )

    first = materializer.materialize_task_inputs(
        execution_id="execution:media-1",
        task_files=(task_file,),
        asset_bindings=assets,
    )
    second = materializer.materialize_task_inputs(
        execution_id="execution:media-1",
        task_files=(task_file,),
        asset_bindings=assets,
    )

    assert second == first
    assert first.required_capabilities == (
        "audio_input",
        "file_input",
        "video_input",
        "vision_input",
    )
    assert len(first.asset_ids) == 4
    assert all("source" not in binding for binding in first.asset_bindings)
    assert all(
        Path(binding["sandbox_path"]).is_relative_to(manager.input_root)
        for binding in first.resolved_asset_bindings
    )
    assert len(resolver.requests) == 8

    materializer.release_execution("execution:media-1")
    assert not any(manager.input_root.iterdir())


def test_empty_task_file_remains_metadata_only_but_empty_asset_is_rejected(
    tmp_path: Path,
) -> None:
    materializer = ManagedProviderInputMaterializer(
        WorkbenchAssetManager(tmp_path / "assets")
    )
    empty_file = TaskFileBinding(
        file_ref="task-file:empty",
        sha256=hashlib.sha256(b"").hexdigest(),
        media_type="text/plain",
        size_bytes=0,
        display_name="empty.txt",
    )
    assert not materializer.materialize_task_inputs(
        execution_id="execution:empty-file",
        task_files=(empty_file,),
        asset_bindings=(),
    ).asset_ids

    empty_asset = AssetBinding(
        asset_ref="asset:empty",
        sha256=hashlib.sha256(b"").hexdigest(),
        media_type="image/png",
        size_bytes=0,
    )
    with pytest.raises(ProviderInputMaterializationError):
        materializer.materialize_task_inputs(
            execution_id="execution:empty-asset",
            task_files=(),
            asset_bindings=(empty_asset,),
        )


def test_plain_text_is_read_once_into_model_safe_content_without_file_capability(
    tmp_path: Path,
) -> None:
    source = tmp_path / "input.txt"
    content = "普通文本/line two".encode("utf-8")
    size, sha256 = _write(source, content)
    binding = TaskFileBinding(
        file_ref="task-file:text",
        sha256=sha256,
        media_type="text/plain",
        size_bytes=size,
        display_name="input.txt",
    )
    resolver = _Resolver({"task-file:text": source})
    materializer = ManagedProviderInputMaterializer(
        WorkbenchAssetManager(tmp_path / "assets")
    )
    materializer.bind_resolver(resolver)

    first = materializer.materialize_task_inputs(
        execution_id="execution:text",
        task_files=(binding,),
        asset_bindings=(),
    )
    source.write_bytes(b"x" * size)
    second = materializer.materialize_task_inputs(
        execution_id="execution:text",
        task_files=(binding,),
        asset_bindings=(),
    )

    assert second == first
    assert first.asset_ids == ()
    assert first.asset_bindings == ()
    assert first.resolved_asset_bindings == ()
    assert first.required_capabilities == ()
    assert first.model_safe_text_inputs[0].content == content.decode("utf-8")
    assert len(resolver.requests) == 1

    materializer.release_execution("execution:text")
    with pytest.raises(
        ProviderInputMaterializationError, match="conflict with frozen metadata"
    ):
        materializer.materialize_task_inputs(
            execution_id="execution:text",
            task_files=(binding,),
            asset_bindings=(),
        )
    assert len(resolver.requests) == 2


def test_declared_plain_text_must_be_valid_utf8(tmp_path: Path) -> None:
    source = tmp_path / "invalid.txt"
    content = b"\xff\xfe"
    size, sha256 = _write(source, content)
    materializer = ManagedProviderInputMaterializer(
        WorkbenchAssetManager(tmp_path / "assets")
    )
    materializer.bind_resolver(_Resolver({"asset:text": source}))

    with pytest.raises(ProviderInputMaterializationError, match="valid UTF-8"):
        materializer.materialize_task_inputs(
            execution_id="execution:invalid-text",
            task_files=(),
            asset_bindings=(
                AssetBinding(
                    asset_ref="asset:text",
                    sha256=sha256,
                    media_type="text/plain",
                    size_bytes=size,
                ),
            ),
        )


def test_task_artifact_bytes_are_frozen_without_an_external_resolver(
    tmp_path: Path,
) -> None:
    content = b"\x89PNG\r\n\x1a\nchild-artifact"
    artifact = ArtifactRef(
        artifact_ref="artifact:child-image",
        sha256=hashlib.sha256(content).hexdigest(),
        media_type="image/png",
        size_bytes=len(content),
    )
    materializer = ManagedProviderInputMaterializer(
        WorkbenchAssetManager(tmp_path / "assets")
    )

    media = materializer.materialize_task_artifacts(
        execution_id="execution:child-media",
        artifacts=(artifact,),
        read_artifact=lambda execution_id, requested: (
            content
            if execution_id == "execution:child-media" and requested == artifact
            else b"wrong"
        ),
    )

    assert media.required_capabilities == ("vision_input",)
    assert len(media.asset_ids) == 1


def test_changed_cache_bytes_never_replace_the_frozen_task_input(
    tmp_path: Path,
) -> None:
    source = tmp_path / "image.png"
    content = b"\x89PNG\r\n\x1a\noriginal"
    size, sha256 = _write(source, content)
    binding = AssetBinding(
        asset_ref="asset:image",
        sha256=sha256,
        media_type="image/png",
        size_bytes=size,
    )
    materializer = ManagedProviderInputMaterializer(
        WorkbenchAssetManager(tmp_path / "assets")
    )
    materializer.bind_resolver(_Resolver({"asset:image": source}))
    media = materializer.materialize_task_inputs(
        execution_id="execution:drift",
        task_files=(),
        asset_bindings=(binding,),
    )
    cached = Path(media.resolved_asset_bindings[0]["sandbox_path"])
    cached.write_bytes(b"\x89PNG\r\n\x1a\nchanged!")

    with pytest.raises(ProviderInputMaterializationError):
        materializer.materialize_task_inputs(
            execution_id="execution:drift",
            task_files=(),
            asset_bindings=(binding,),
        )


def test_restart_removes_only_owned_complete_and_partial_cache_entries(
    tmp_path: Path,
) -> None:
    manager = WorkbenchAssetManager(tmp_path / "assets")
    owned = manager.input_root / ("a" * 64)
    owned.mkdir()
    (owned / "frozen.asset").write_bytes(b"old")
    (owned / "input-crash.partial").write_bytes(b"partial")
    unrelated = manager.input_root / "host-owned-input.bin"
    unrelated.write_bytes(b"keep")

    ManagedProviderInputMaterializer(manager)

    assert not owned.exists()
    assert unrelated.read_bytes() == b"keep"
