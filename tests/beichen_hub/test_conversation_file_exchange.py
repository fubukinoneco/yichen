from __future__ import annotations

import asyncio
import base64
import gzip
import io
import json
import os
import stat
import struct
import tarfile
import zipfile
import zlib
from pathlib import Path
from types import SimpleNamespace

import pytest

from core.beichen_hub import (
    AttachmentContentPart, AttachmentLocator, AttachmentLocatorKind,
    AttachmentMediaType, AttachmentReference, ControlMode, CurrentContentAdapter,
    EngineeringCapabilityProvider, EngineeringConfig, MessagePayload,
)
from core.beichen_hub.connectors.napcat import NapCatQQConnector, NapCatSettingsStore
from core.beichen_hub.authz import BeichenAuthorizationCapabilityPolicy
from core.beichen_hub.connectors.onebot_server import OneBotReverseWebSocketServer
from core.beichen_hub.contracts import HubResponse, HubResponseKind, ResponseAttachmentItem
from core.beichen_hub.errors import (
    HUB_ENGINEERING_BINARY_FILE_DENIED,
    HUB_ENGINEERING_PATH_INVALID,
    HUB_ENGINEERING_PATH_TYPE_INVALID,
    HUB_ENGINEERING_READ_LIMIT_EXCEEDED,
    HubRuntimeError,
)
from core.beichen_hub.information_control.adapters import LegacyInboundEventAdapter
from core.beichen_hub.sidecar_application import _materialize_response_attachment
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings

from .runtime_factories import message_event


def _zip_bytes(name="skill/SKILL.md", content="# Skill\nRead the selected page.\n"):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        archive.writestr(name, content)
    return output.getvalue()


def _server(tmp_path):
    return OneBotReverseWebSocketServer(
        connector=NapCatQQConnector(), settings_store=NapCatSettingsStore(tmp_path / "napcat", route_provider=lambda: []),
        claim_responses=lambda **kwargs: (), ack_response=lambda *args, **kwargs: None,
        nack_response=lambda *args, **kwargs: None, artifact_dir=tmp_path / "artifacts",
    )


def _provider(tmp_path, roots=()):
    return EngineeringCapabilityProvider(
        config=EngineeringConfig(), project_root=str(tmp_path), workspace_root=str(tmp_path),
        artifact_root=str(tmp_path / "artifacts"), additional_roots=lambda: roots,
    )


@pytest.mark.parametrize("channel", ["native", "qq", "qq_group"])
def test_zip_attachment_projects_as_text_reads_and_returns_on_original_channel(tmp_path, channel):
    content = _zip_bytes()
    filename = "gpt\u9875\u9762\u753b\u753bskill_remote_agent.zip"
    if channel.startswith("qq"):
        server = _server(tmp_path)
        requests = []

        async def request(websocket, action, **kwargs):
            requests.append(action)
            return {"data": {"base64": base64.b64encode(content).decode("ascii")}}

        server._request_onebot_action = request
        raw = {"post_type": "message", "message_type": "private", "message_id": 922203177,
               "user_id": 123456, "self_id": 654321, "time": 1,
               "message": [{"type": "file", "data": {"file": filename, "file_id": "real-file-id", "file_size": str(len(content))}}]}
        if channel == "qq_group":
            raw.update({"message_type": "group", "group_id": 777888})
            raw["message"].append({"type": "at", "data": {"qq": "654321"}})
        rewritten = asyncio.run(server._with_materialized_attachments(object(), raw))
        assert requests == [{"action": "get_file", "params": {"file_id": "real-file-id"}}]
        information = server._connector.information_from_onebot_event(rewritten)
        event = server._connector.bridge.to_inbound_event(information)
        attachment = event.payload.content[0].attachment
        path = Path(attachment.locators[0].value)
        assert attachment.size_bytes == len(content)
        assert attachment.metadata["connector_asset_id"] == "real-file-id"
    else:
        path = tmp_path / "uploads" / filename
        path.parent.mkdir()
        path.write_bytes(content)
        attachment = AttachmentReference(
            media_type=AttachmentMediaType.FILE, filename=filename, size_bytes=len(content),
            locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(path))],
        )
        event = message_event("native-file").model_copy(update={
            "payload": MessagePayload(content=[AttachmentContentPart(attachment=attachment)]),
        })
    assert path.read_bytes() == content
    normalized = LegacyInboundEventAdapter().adapt(event)
    part = normalized.content[0]
    assert part.durable_reference == str(path)
    projected = CurrentContentAdapter()._convert_projected_part(part, source_event=event)
    assert projected.type == "text" and projected.media is None
    assert "legacy-attachment" not in projected.text
    assert str(path) == json.loads(projected.text.split("]", 1)[1])["path"]
    provider = _provider(tmp_path)
    entries = provider.files.list_zip(path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    assert entries["entries"][0]["name"] == "skill/SKILL.md"
    # A later turn needs only the disclosed path, not the old event or attachment ID.
    readback = _provider(tmp_path).files.read_zip_text(
        path=str(path), member="skill/SKILL.md", start_line=1, max_lines=100, control_mode=ControlMode.WORKSPACE,
    )
    assert readback["content"].startswith("# Skill")
    extracted = provider.files.extract_zip(path=str(path), destination=str(tmp_path / "unpacked"), control_mode=ControlMode.WORKSPACE)
    assert (Path(extracted["path"]) / "skill" / "SKILL.md").read_text() == readback["content"]
    delivered = provider.files.deliver_file(path=str(path), filename=filename, media_type="file", control_mode=ControlMode.WORKSPACE)
    response_attachment = AttachmentReference.model_validate(delivered["_response_attachments"][0])
    assert Path(response_attachment.locators[0].value).read_bytes() == content
    if channel == "native":
        manager = ArtifactManager(MediaSettings(allowed_local_roots=[str(tmp_path / "artifacts")], artifact_dir=str(tmp_path / "artifacts")))
        native = _materialize_response_attachment(response_attachment.model_dump(mode="json"), artifact_manager=manager)
        assert native["filename"] == filename
    else:
        response = HubResponse(run_id="run_" + "1" * 32, inbound_event_id=event.event_id,
                               sequence=1, kind=HubResponseKind.PROGRESS,
                               reply_target=event.reply_target, items=[ResponseAttachmentItem(attachment=response_attachment)])
        output = server._connector.bridge.response_to_output_action(response)
        action = server._connector.onebot_actions_from_output(output)
        assert action[0]["action"] == ("upload_group_file" if channel == "qq_group" else "upload_private_file")
        assert action[0]["params"]["name"] == filename


@pytest.mark.skipif(os.name != "nt", reason="requires a real Windows local drive")
def test_extract_zip_materializes_under_windows_managed_root(tmp_path):
    native_root = Path("\\\\?\\" + str(tmp_path))
    provider = _provider(native_root)
    assert provider.resolver.workspace_root == native_root
    member = "notes/readme.txt"
    content = b"ordinary archive text\r\n"
    archive = _zip_bytes(member, content)
    source = tmp_path / "input.zip"
    source.write_bytes(archive)

    result = provider.files.extract_zip(path="input.zip", destination="out", control_mode=ControlMode.WORKSPACE)

    assert result == {"path": str(native_root / "out"), "entry_count": 1, "status": "completed"}
    assert (tmp_path / "out" / member).read_bytes() == content
    assert source.read_bytes() == archive
    assert not list(tmp_path.glob(".beichen-unzip-*"))


@pytest.mark.parametrize("group", [False, True])
def test_onebot_file_url_fallback_preserves_platform_id_and_uses_bounded_downloader(tmp_path, monkeypatch, group):
    server = _server(tmp_path)
    requests = []
    data = _zip_bytes()

    async def request(websocket, action, **kwargs):
        requests.append(action)
        if action["action"] == "get_file":
            return {"data": {"file": str(tmp_path.parent / "not-permitted.zip")}}
        return {"data": {"url": "https://files.example.test/attachment"}}

    def download(url, destination, **options):
        assert options["maximum"] == 2 * 1024**3
        assert options["expected_bytes"] == len(data) and options["identity_only"]
        assert url == "https://files.example.test/attachment"
        destination.write_bytes(data)

    monkeypatch.setattr("core.beichen_hub.connectors.napcat_attachment.download_public", download)
    server._request_onebot_action = request
    payload = {"group_id": 555666} if group else {}
    result = asyncio.run(server._materialize_onebot_file(object(), payload, {"file": "skill.zip", "file_id": "id-1", "file_size": str(len(data))}))
    assert requests[-1]["action"] == ("get_group_file_url" if group else "get_private_file_url")
    assert requests[-1]["params"]["file_id"] == "id-1"
    assert Path(result["url"]).read_bytes() == data


def test_unavailable_qq_file_degrades_in_same_message_and_does_not_block_text(tmp_path):
    server = _server(tmp_path)

    async def request(*args, **kwargs):
        raise RuntimeError("private diagnostic")

    server._request_onebot_action = request
    payload = {"message_id": 91, "message": [{"type": "text", "data": {"text": "keep this"}},
        {"type": "file", "data": {"file": "skill.zip", "file_id": "id-1"}}]}
    result = asyncio.run(server._with_materialized_attachments(object(), payload))
    assert result["message"][0] == payload["message"][0]
    assert result["message"][1]["data"]["file_id"] == "id-1"
    assert "url" not in result["message"][1]["data"]
    assert result["message_id"] == 91
    assert "file_materialization_failed" in str(result)
    assert "private diagnostic" not in str(result)


@pytest.mark.parametrize(("name", "reason"), [
    ("../outside.md", "parent_traversal"),
    ("/absolute.md", "absolute_member_path"),
    ("C:/outside.md", "member_stream_or_drive"),
    ("safe/../../outside.md", "parent_traversal"),
    ("safe/CON", "windows_reserved_name"),
    ("safe/trailing.", "windows_trailing_dot_or_space"),
])
def test_archive_paths_cannot_escape_or_alias_windows_targets(tmp_path, name, reason):
    path = tmp_path / "bad.zip"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("healthy.txt", "strict tools must not skip the bad entry")
        archive.writestr(name, "unsafe member")
    service = _provider(tmp_path).files
    args = {"path": str(path), "control_mode": ControlMode.WORKSPACE}
    for call in (
        lambda: service.list_zip(**args, offset=0, limit=10),
        lambda: service.read_zip_text(**args, member="healthy.txt", start_line=1, max_lines=10),
        lambda: service.extract_zip(**args, destination="out"),
    ):
        with pytest.raises(HubRuntimeError) as caught:
            call()
        assert caught.value.code == HUB_ENGINEERING_PATH_INVALID
        assert caught.value.details == {"archive_stage": "metadata", "archive_reason": reason, "member_index": 2}
        assert name not in str(caught.value)
    assert not (tmp_path / "out").exists()
    assert not list(tmp_path.glob(".beichen-unzip-*"))


def test_archive_links_and_compression_bombs_are_rejected(tmp_path):
    path = tmp_path / "linked.zip"
    with zipfile.ZipFile(path, "w") as archive:
        item = zipfile.ZipInfo("link")
        item.external_attr = (stat.S_IFLNK | 0o777) << 16
        archive.writestr(item, "../../outside")
    with pytest.raises(HubRuntimeError):
        _provider(tmp_path).files.list_zip(path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    path.write_bytes(_zip_bytes("bomb", "0" * (8 * 1024 * 1024)))
    with pytest.raises(HubRuntimeError):
        _provider(tmp_path).files.list_zip(path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)


@pytest.mark.parametrize("failure", ["crc", "compression", "header"])
def test_zip_member_errors_are_typed_and_extraction_cleans_staging(tmp_path, failure):
    member = "private_member_name.txt"
    path = tmp_path / "synthetic.zip"
    # Match the second member's headers without depending on zipfile internals.
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("first.txt", b"first extracted into staging\n")
        archive.writestr(member, b"second unique text\n")
    data = bytearray(path.read_bytes())
    first_central = data.index(b"PK\x01\x02")
    central = data.index(b"PK\x01\x02", first_central + 4)
    local, = struct.unpack_from("<I", data, central + 42)
    if failure == "crc":
        data[data.index(b"second unique text")] ^= 1
        reason = "crc_mismatch"
    elif failure == "compression":
        struct.pack_into("<H", data, local + 8, 99)
        struct.pack_into("<H", data, central + 10, 99)
        reason = "unsupported_compression"
    else:
        data[local] ^= 1
        reason = "invalid_member_data"
    path.write_bytes(data)
    service = _provider(tmp_path).files
    args = {"path": str(path), "control_mode": ControlMode.WORKSPACE}
    if failure != "compression":
        listed = service.list_zip(**args, offset=0, limit=10)
        assert listed["verification_level"] == "metadata_only"
    for call in (
        lambda: service.read_zip_text(**args, member=member, start_line=1, max_lines=10),
        lambda: service.extract_zip(**args, destination="out"),
    ):
        with pytest.raises(HubRuntimeError) as caught:
            call()
        assert caught.value.code == HUB_ENGINEERING_PATH_TYPE_INVALID
        assert caught.value.details["archive_reason"] == reason
        assert caught.value.details["member_index"] == 2
        assert member not in str(caught.value)
        assert str(tmp_path) not in str(caught.value)
        assert not (tmp_path / "out").exists()
        assert not list(tmp_path.glob(".beichen-unzip-*"))


@pytest.mark.parametrize(("content", "code", "reason"), [
    pytest.param(b"\xff\n", HUB_ENGINEERING_BINARY_FILE_DENIED, "text_encoding_invalid", id="invalid-utf8"),
    pytest.param(b"\x00\n", HUB_ENGINEERING_BINARY_FILE_DENIED, "text_encoding_invalid", id="nul"),
    pytest.param(b"x" * (256 * 1024 + 1), HUB_ENGINEERING_READ_LIMIT_EXCEEDED, "text_line_limit", id="long-line"),
])
def test_zip_member_text_failures_are_not_permission_errors(tmp_path, content, code, reason):
    path = tmp_path / "synthetic.zip"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("text.txt", content)
    with pytest.raises(HubRuntimeError) as caught:
        _provider(tmp_path).files.read_zip_text(
            path=str(path), member="text.txt", start_line=1, max_lines=1, control_mode=ControlMode.WORKSPACE,
        )
    assert caught.value.code == code
    assert caught.value.details == {"archive_stage": "member", "archive_reason": reason, "member_index": 1}


@pytest.mark.parametrize("archive_kind", ["broken_zip", "tar", "gzip"])
def test_zip_reports_recognizable_unsupported_format_not_guessed_from_suffix(tmp_path, archive_kind):
    path = tmp_path / "input.tar.gz"
    if archive_kind == "tar":
        with tarfile.open(path, "w", format=tarfile.USTAR_FORMAT) as archive:
            item = tarfile.TarInfo("text.txt")
            item.size = 3
            archive.addfile(item, io.BytesIO(b"abc"))
    elif archive_kind == "gzip":
        path.write_bytes(gzip.compress(b"not necessarily TAR"))
    else:
        path.write_bytes(_zip_bytes()[:-22])
    with pytest.raises(HubRuntimeError) as caught:
        _provider(tmp_path).files.list_zip(path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    assert caught.value.code == HUB_ENGINEERING_PATH_TYPE_INVALID
    assert caught.value.details["archive_reason"] == (
        "invalid_zip" if archive_kind == "broken_zip" else "unsupported_archive_format"
    )
    # An extension alone cannot disqualify a readable ZIP.
    path.write_bytes(_zip_bytes())
    assert _provider(tmp_path).files.list_zip(
        path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE,
    )["entry_count"] == 1


def test_zip_member_selector_is_not_a_truncated_prefix(tmp_path):
    path = tmp_path / "synthetic.zip"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("a" * 4096 + ".txt", "long name")
        archive.writestr("a" * 256, "other file")
    entries = _provider(tmp_path).files.list_zip(
        path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE,
    )["entries"]
    assert entries[0]["name"] is None
    assert entries[0]["name_truncated"] is True
    assert entries[0]["name_preview"] == entries[1]["name"]
    assert entries[1]["name_truncated"] is False


@pytest.mark.parametrize("header", ["central", "local"])
def test_zip_filename_encoding_is_distinct_from_member_text_encoding(tmp_path, header):
    path = tmp_path / "synthetic.zip"
    data = bytearray(_zip_bytes("sample.txt"))
    central = data.index(b"PK\x01\x02")
    if header == "central":
        flag_offset, name_offset = central + 8, central + 46
    else:
        flag_offset, name_offset = 6, 30
    data[flag_offset + 1] |= 8  # ZIP UTF-8 filename flag.
    data[name_offset] = 0xFF
    path.write_bytes(data)
    with pytest.raises(HubRuntimeError) as caught:
        _provider(tmp_path).files.read_zip_text(
            path=str(path), member="sample.txt", start_line=1, max_lines=1, control_mode=ControlMode.WORKSPACE,
        )
    assert caught.value.details == {
        "archive_stage": "container" if header == "central" else "member",
        "archive_reason": "filename_encoding_invalid",
        **({"member_index": 1} if header == "local" else {}),
    }


def test_zip_rejects_effective_member_selector_collisions(tmp_path):
    path = tmp_path / "synthetic.zip"
    with zipfile.ZipFile(path, "w") as archive:
        for filename in ("first.txt", "second.txt"):
            item = zipfile.ZipInfo(filename)
            unicode_path = struct.pack("<BI", 1, zlib.crc32(filename.encode("ascii"))) + b"alias.txt"
            item.extra = struct.pack("<HH", 0x7075, len(unicode_path)) + unicode_path
            archive.writestr(item, filename)
    with zipfile.ZipFile(path) as archive:
        if not all(item.filename == "alias.txt" for item in archive.infolist()):
            pytest.skip("The stdlib does not apply the Unicode path extra field on this Python version.")
    with pytest.raises(HubRuntimeError) as caught:
        _provider(tmp_path).files.list_zip(path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    assert caught.value.details == {
        "archive_stage": "metadata", "archive_reason": "duplicate_member_path", "member_index": 2,
    }


def test_zip_duplicate_local_header_cannot_leak_member_names_via_zipfile_warnings(tmp_path):
    path = tmp_path / "synthetic.zip"
    with zipfile.ZipFile(path, "w") as archive:
        archive.writestr("private-first.txt", "first")
        archive.writestr("private-second.txt", "second")
    data = bytearray(path.read_bytes())
    first_central = data.index(b"PK\x01\x02")
    second_central = data.index(b"PK\x01\x02", first_central + 4)
    struct.pack_into("<I", data, second_central + 42, 0)
    path.write_bytes(data)
    with pytest.raises(HubRuntimeError) as caught:
        _provider(tmp_path).files.list_zip(path=str(path), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    assert caught.value.details == {
        "archive_stage": "metadata", "archive_reason": "duplicate_member_header", "member_index": 2,
    }
    assert "private-" not in str(caught.value)


def test_file_tools_accept_only_default_or_explicitly_configured_roots(tmp_path):
    root = tmp_path / "beichen"
    root.mkdir()
    external = tmp_path / "napcat"
    external.mkdir()
    file = external / "received.zip"
    file.write_bytes(_zip_bytes())
    with pytest.raises(HubRuntimeError):
        _provider(root).files.list_zip(path=str(file), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    provider = _provider(root, (str(external),))
    listed = provider.files.list_zip(path=str(file), offset=0, limit=10, control_mode=ControlMode.WORKSPACE)
    assert listed["entry_count"] == 1
    assert provider.files.read_zip_text(path=listed["path"], member=listed["entries"][0]["name"],
                                      start_line=1, max_lines=10, control_mode=ControlMode.WORKSPACE)["content"].startswith("# Skill")
    with pytest.raises(HubRuntimeError):
        provider.files.deliver_file(path=str(tmp_path / "outside.txt"), media_type="file", control_mode=ControlMode.WORKSPACE)
    with pytest.raises(HubRuntimeError):
        provider.files.list_zip(path=str(file), offset=0, limit=10, control_mode=ControlMode.FULL_SYSTEM)


def test_newly_created_file_is_deliverable_without_an_inbound_attachment(tmp_path):
    provider = _provider(tmp_path)
    provider.files.write_text_current(path="result.md", content="generated result", create_parents=False, control_mode=ControlMode.WORKSPACE)
    output = provider.files.deliver_file(path="result.md", media_type="file", control_mode=ControlMode.WORKSPACE)
    assert Path(output["_response_attachments"][0]["locators"][0]["value"]).read_text() == "generated result"
    registrations = {item.definition.capability_id: item for item in provider.load()}
    for name in ("list_zip", "read_zip_text", "extract_zip", "deliver_file", "write_text", "replace_text"):
        definition = registrations[f"engineering.fs.{name}"].definition
        assert ControlMode.WORKSPACE in definition.allowed_control_modes
        decision = BeichenAuthorizationCapabilityPolicy().evaluate(
            SimpleNamespace(capability_id=definition.capability_id, llm_name=definition.llm_name),
            definition, SimpleNamespace(root_event=None),
        )
        assert decision.outcome.value == "allow"


def test_delivery_rejects_outside_artifact_root_before_creating_it(tmp_path):
    root = tmp_path / "beichen"
    root.mkdir()
    (root / "answer.txt").write_text("answer")
    outside = tmp_path / "must-not-be-created"
    provider = EngineeringCapabilityProvider(
        config=EngineeringConfig(), project_root=str(root), workspace_root=str(root),
        artifact_root=str(outside),
    )
    with pytest.raises(HubRuntimeError):
        provider.files.deliver_file(path="answer.txt", media_type="file", control_mode=ControlMode.WORKSPACE)
    assert not outside.exists()


@pytest.mark.skipif(os.name != "nt", reason="exercises native Windows paths")
@pytest.mark.parametrize("owner_verbatim", [False, True])
def test_delivery_accepts_owned_verbatim_artifact_root_but_not_verbatim_user_path(tmp_path, owner_verbatim):
    prefix = "\\\\?\\"
    root = tmp_path / "beichen"
    root.mkdir()
    source = root / "answer.txt"
    source.write_bytes(b"synthetic answer")
    artifact_root = root / "artifacts"
    owner_root = prefix + str(root) if owner_verbatim else str(root)
    provider = EngineeringCapabilityProvider(
        config=EngineeringConfig(), project_root=owner_root, workspace_root=owner_root,
        artifact_root=prefix + str(artifact_root),
    )
    with pytest.raises(HubRuntimeError) as caught:
        provider.files.deliver_file(path=prefix + str(source), media_type="file", control_mode=ControlMode.WORKSPACE)
    assert caught.value.code == HUB_ENGINEERING_PATH_INVALID
    assert not artifact_root.exists()

    delivery = provider.files.deliver_file(path="answer.txt", media_type="file", control_mode=ControlMode.WORKSPACE)
    attachment, = delivery["_response_attachments"]
    assert attachment["filename"] == "answer.txt"
    assert attachment["size_bytes"] == len(b"synthetic answer")
    locator, = attachment["locators"]
    copied = artifact_root / (attachment["attachment_id"] + ".txt")
    assert Path(locator["value"]).samefile(copied)
    assert copied.read_bytes() == source.read_bytes() == b"synthetic answer"


@pytest.mark.skipif(os.name != "nt", reason="exercises native Windows paths")
@pytest.mark.parametrize("artifact_kind", ["outside", "unc", "device"])
def test_delivery_does_not_translate_unowned_verbatim_artifact_roots(tmp_path, artifact_kind):
    prefix = "\\\\?\\"
    root = tmp_path / "beichen"
    root.mkdir()
    (root / "answer.txt").write_bytes(b"synthetic answer")
    outside = tmp_path / "outside"
    artifacts = {
        "outside": prefix + str(outside),
        "unc": prefix + "UNC\\example.invalid\\share\\artifacts",
        "device": prefix + "GLOBALROOT\\Device\\artifacts",
    }
    provider = EngineeringCapabilityProvider(
        config=EngineeringConfig(), project_root=str(root), workspace_root=str(root),
        artifact_root=artifacts[artifact_kind],
    )
    with pytest.raises(HubRuntimeError) as caught:
        provider.files.deliver_file(path="answer.txt", media_type="file", control_mode=ControlMode.WORKSPACE)
    assert caught.value.code == HUB_ENGINEERING_PATH_INVALID
    assert not outside.exists()
    assert not (root / "artifacts").exists()


def test_qq_local_export_requires_explicit_root_and_reuses_bytes_without_copy(tmp_path):
    server = _server(tmp_path)
    root = tmp_path / "napcat-downloads"
    root.mkdir()
    path = root / "archive.zip"
    path.write_bytes(_zip_bytes())
    with pytest.raises(Exception, match="outside allowed roots"):
        server._file_data_from_action_result({"file": "archive.zip"}, {"file": str(path)})
    server._settings_store.update({"media": {"file_allowed_roots": [str(root)]}})
    materialized = server._file_data_from_action_result({"file": "archive.zip"}, {"file": str(path)})
    assert materialized["url"] == str(path)
    assert not list((tmp_path / "artifacts").iterdir())


def test_qq_size_mismatch_and_private_url_never_become_readable_files(tmp_path):
    server = _server(tmp_path)
    with pytest.raises(ValueError, match="size does not match"):
        server._file_data_from_action_result({"file": "x.zip", "file_size": "999"}, {"base64": "eA=="})
    with pytest.raises(Exception, match="safe attachment export"):
        server._file_data_from_action_result({"file": "x.zip"}, {"url": "http://127.0.0.1/private"})
    assert not list((tmp_path / "artifacts").iterdir())


def test_default_root_does_not_depend_on_optional_napcat_configuration(tmp_path):
    provider = _provider(tmp_path)

    def unavailable():
        raise RuntimeError("optional QQ settings damaged")

    provider.resolver._additional_roots = unavailable
    (tmp_path / "local.txt").write_text("native still works")
    assert provider.files.read_text(path=str(tmp_path / "local.txt"), start_line=1, max_lines=10,
                                    control_mode=ControlMode.WORKSPACE)["content"] == "native still works"


def test_qq_message_budget_is_checked_before_downloading_the_next_file(tmp_path, monkeypatch):
    import core.beichen_hub.connectors.onebot_server as onebot

    monkeypatch.setattr(onebot, "_MAX_MESSAGE_FILE_BYTES", 5)
    server = _server(tmp_path)
    requests = []

    async def request(websocket, action, **kwargs):
        requests.append(action)
        return {"data": {"base64": base64.b64encode(b"abc").decode("ascii")}}

    server._request_onebot_action = request
    payload = {"message": [{"type": "file", "data": {"file": f"{index}.txt", "file_id": str(index), "file_size": "3"}}
                           for index in range(3)]}
    result = asyncio.run(server._with_materialized_attachments(object(), payload))
    assert len(requests) == 1
    assert len(result["message"]) == 3
    assert [part["data"]["file_id"] for part in result["message"] if "url" not in part["data"]] == ["1", "2"]
    assert len(list((tmp_path / "artifacts").iterdir())) == 1
