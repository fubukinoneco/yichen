from io import BytesIO
import json
import os
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

from PIL import Image
import pytest

from core.beichen_hub.capabilities.external_cli import ExternalCliProvider
from core.beichen_hub.contracts import AttachmentReference, CapabilityPolicyOutcome
from core.beichen_hub.sequence_protocol.package_archive import archive_bytes, read_archive
from core.beichen_hub.sequence_protocol.standard_skill_package import (
    export_standard_skill_files, from_standard_skill_archive, read_owned_standard_skill,
)
from core.beichen_hub.sidecar_application import _materialize_response_attachment
from core.shared.official_cli_agents import OfficialCliAgents, OfficialCliError, _parse_final
from core.shared.official_cli_image import generate_codex_image
from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import MediaSettings


def test_external_skill_round_trip():
    path = Path(__file__).resolve().parents[2] / "tools/examples/external-skills/gpt-drawing/SKILL.md"
    source = {"gpt-drawing/SKILL.md": path.read_bytes()}
    definition, owned = from_standard_skill_archive(read_archive(archive_bytes(source)))
    assert definition.display_name == "调用gpt绘画"
    assert definition.package_id.startswith("user.tools.imported_agent_skill.")
    for label in ("调用gpt绘画", "gpt-drawing"):
        restored = read_owned_standard_skill(definition.model_copy(update={"display_name": label}), owned)
        assert export_standard_skill_files(restored) == source
    assert "gpt_image_generate" in restored.body


@pytest.mark.skipif(os.name != "nt", reason="native CLI image pins use Windows handles")
def test_official_cli_delegation_to_real_attachment(tmp_path, monkeypatch):
    artifacts = ArtifactManager(MediaSettings(), base_dir=tmp_path)
    service = OfficialCliAgents(tmp_path)
    provider = ExternalCliProvider(service, artifacts)
    assert provider.service() is service
    monkeypatch.setattr(service, "enabled_options", lambda: {"codex": "Codex"})
    thread = str(uuid4())
    directory = tmp_path / "generated_images" / thread
    directory.mkdir(parents=True)
    png = directory / "ig_123.png"
    output = BytesIO()
    Image.new("RGB", (7, 9), "teal").save(output, format="PNG")
    png.write_bytes(output.getvalue())
    events = [
        {"type": "thread.started", "thread_id": thread},
        {"type": "turn.started"},
        {"type": "item.completed", "item": {"type": "tool_call", "tool": "image_generation"}},
        {"type": "item.completed", "item": {"type": "agent_message", "text": "Not a file:\u2028C:/unrelated.png"}},
        {"type": "turn.completed"},
    ]
    started = png.stat().st_mtime_ns - 1
    def draw(prompt, *, cancelled):
        stdout = "\r\n".join(json.dumps(event, ensure_ascii=False) for event in events)
        return _parse_final("codex", stdout, drawing=True), tmp_path, started

    monkeypatch.setattr(service, "run_codex_drawing", draw)
    text, drawing = provider.load()
    args = {"prompt": "一张青绿色的卡片"}
    context = SimpleNamespace(is_cancelled=lambda: False)
    assert drawing.manual_confirmation_only
    assert drawing.guard.evaluate(SimpleNamespace(arguments=args), drawing.definition,
                                  context).outcome == CapabilityPolicyOutcome.REQUIRE_CONFIRMATION
    reply = drawing.handler.execute(args, context)
    assert reply["status"] == "prepared"
    attachment, = reply.pop("_response_attachments")
    delivered = AttachmentReference.model_validate(_materialize_response_attachment(attachment, artifact_manager=artifacts))
    path = Path(delivered.locators[0].value)
    assert path.parent == artifacts.artifact_dir and path.read_bytes() == output.getvalue()
    assert not any(str(tmp_path) in str(value) for value in reply.values())
    monkeypatch.setattr(service, "run", lambda cli_id, prompt, cancelled: "text only")
    assert text.handler.execute({"cli_id": "codex", **args}, context) == {"status": "completed", "reply": "text only"}
    with pytest.raises(OfficialCliError, match="cancelled"):
        generate_codex_image(service, "test", cancelled=lambda: True)
    started += 2
    with pytest.raises(OfficialCliError, match="unverified"):
        generate_codex_image(service, "test")
    started = 0
    png.write_bytes(b"not a PNG")
    with pytest.raises(OfficialCliError, match="unverified"):
        generate_codex_image(service, "test")
    png.write_bytes(output.getvalue())
    for extra in (events[0], events[2], {"type": "item.completed", "item": {"type": "tool_call", "tool": "other"}}):
        events.insert(-1, extra)
        with pytest.raises(OfficialCliError, match="unverified"):
            generate_codex_image(service, "test")
        events.pop(-2)
    events.pop(2)
    with pytest.raises(OfficialCliError, match="unverified"):
        generate_codex_image(service, "test")
