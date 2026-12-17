"""Exercise the real desktop worker switch, without launching a personal workspace."""
import io
import json
import os
from pathlib import Path
import subprocess
import sys
from types import SimpleNamespace
from xml.etree import ElementTree
from zipfile import ZipFile

from PIL import Image
import pytest


ROOT = Path(__file__).resolve().parents[1]
ENTRY = ROOT / "tools" / "sidecar" / "beichen-sidecar-entry.py"


def invoke(directory, payload):
    manifest = directory / "request.json"
    manifest.write_text(json.dumps(payload), encoding="utf-8")
    return subprocess.run(
        [sys.executable, "-B", str(ENTRY), "--note-conversion", str(manifest)],
        env={**os.environ, "PYTHONPATH": str(ROOT)},
        cwd=directory, capture_output=True, timeout=45, check=False,
    )


def test_picker_manifest_to_word_pages_without_ai_or_overwrite(tmp_path):
    inputs = []
    for name, color in [("page-b.png", "red"), ("page-a.jpg", "blue")]:
        path = tmp_path / name
        Image.new("RGB", (32, 16), color).save(path)
        inputs.append(str(path))
    inspected = invoke(tmp_path, {"action": "inspect", "inputs": inputs})
    assert inspected.returncode == 0, inspected.stderr
    info = json.loads(inspected.stdout)
    assert info["supported"] and info["kind"] == "image"
    assert [item["name"] for item in info["inputs"]] == ["page-b.png", "page-a.jpg"]
    target = tmp_path / "new book.docx"
    request = {"action": "convert", "inputs": inputs, "output": str(target),
               "options": {"format": "docx", "process_photos": False}}
    converted = invoke(tmp_path, request)
    assert converted.returncode == 0 and json.loads(converted.stdout)["page_count"] == 2
    book = target.read_bytes()
    with ZipFile(io.BytesIO(book)) as archive:
        document = ElementTree.fromstring(archive.read("word/document.xml"))
        rels = ElementTree.fromstring(archive.read("word/_rels/document.xml.rels"))
        images = {r.attrib["Id"]: r.attrib["Target"] for r in rels}
        rel_id = "{http://schemas.openxmlformats.org/officeDocument/2006/relationships}embed"
        parts = [images[n.attrib[rel_id]] for n in document.iter() if rel_id in n.attrib]
        assert [archive.read("word/" + name) for name in parts] == [
            Path(name).read_bytes() for name in inputs
        ]
    assert invoke(tmp_path, request).returncode != 0
    assert target.read_bytes() == book


def test_frozen_workbench_uses_only_the_installed_worker(tmp_path, monkeypatch):
    from core.shared import note_conversion_client as client

    runtime = tmp_path / "runtime"
    worker = runtime / "beichen-sidecar" / "beichen-sidecar.exe"
    worker.parent.mkdir(parents=True)
    worker.touch()
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(runtime / "llm-workbench-sidecar" / "llm-workbench-sidecar.exe"))

    def run(_, argv, **kwargs):
        assert argv == [str(worker), "--note-conversion", "-"]
        assert kwargs["environment_mode"] == "replace" and "PYTHONPATH" not in kwargs["environment"]
        assert json.loads(kwargs["input_bytes"])["inputs"] == ["a.jpg"]
        return SimpleNamespace(exit_code=0, stdout=b'{"kind":"image","supported":true}')

    monkeypatch.setattr(client.ControlledProcessRunner, "run", run)
    assert client.run_conversion("inspect", [Path("a.jpg")])["supported"]
    worker.unlink()
    with pytest.raises(ValueError, match="installation unavailable") as error:
        client.run_conversion("inspect", [Path("a.jpg")])
    assert error.value.code == "runtime_unavailable"


@pytest.mark.parametrize("operation", ["inspect", "convert"])
@pytest.mark.parametrize(("exit_code", "expected"), [
    (3, "runtime_unavailable"), (4, "invalid_option"), (5, "limits_exceeded"), (1, "note_conversion_failed"),
])
def test_frozen_note_worker_maps_known_legacy_exit_codes_without_copying_output(
    tmp_path, monkeypatch, operation, exit_code, expected,
):
    from core.shared import note_conversion_client as client
    from core.shared.note_skill_documents import NoteToolError, prepare_note_result

    worker = tmp_path / "beichen-sidecar" / "beichen-sidecar.exe"
    worker.parent.mkdir()
    worker.touch()
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(tmp_path / "llm-workbench-sidecar" / "llm-workbench-sidecar.exe"))
    target = tmp_path / "never.docx"

    def run(_, argv, **kwargs):
        assert argv == [str(worker), "--note-conversion", "-"]
        assert json.loads(kwargs["input_bytes"])["action"] == operation
        return SimpleNamespace(exit_code=exit_code, stdout=b'{"error":"D:/private/file"}', stderr=b"secret")

    monkeypatch.setattr(client.ControlledProcessRunner, "run", run)
    with pytest.raises(NoteToolError) as error:
        prepare_note_result(operation, {}, sources=[tmp_path / "source.bin"], target=target)
    assert error.value.code == expected and str(error.value) == expected
    assert not target.exists()


def test_note_worker_emits_page_png_and_bounded_failure_receipt(tmp_path):
    photo = tmp_path / "original.png"
    Image.new("RGB", (32, 16), "red").save(photo)
    target = tmp_path / "page.png"
    request = {"action": "read_page", "inputs": [str(photo)], "output": str(target),
               "options": {"page": 1, "box": [50, 0, 100, 100]}}
    rendered = invoke(tmp_path, request)
    assert rendered.returncode == 0, rendered.stderr
    assert json.loads(rendered.stdout)["width"] == 16
    with Image.open(target) as frame:
        assert frame.size == (16, 16) and frame.getpixel((0, 0)) == (255, 0, 0)
    original = target.read_bytes()
    blocked = invoke(tmp_path, request)
    assert blocked.returncode != 0 and json.loads(blocked.stdout) == {"error": "output_exists"}
    assert target.read_bytes() == original


@pytest.mark.parametrize("host", ["llm-workbench-sidecar", "beichen-sidecar"])
def test_installed_hosts_isolate_page_worker_and_keep_non_success_receipt(tmp_path, monkeypatch, host):
    from core.shared import note_conversion_client as client

    runtime = tmp_path / "runtime"
    worker = runtime / "beichen-sidecar" / "beichen-sidecar.exe"
    worker.parent.mkdir(parents=True)
    worker.touch()
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "executable", str(runtime / host / f"{host}.exe"))
    target = tmp_path / "page.png"
    attempts = []

    def run(_, argv, **kwargs):
        assert argv == [str(worker), "--note-conversion", "-"]
        assert kwargs["timeout_seconds"] > 0 and kwargs["environment_mode"] == "replace"
        attempts.append(json.loads(kwargs["input_bytes"]))
        return SimpleNamespace(exit_code=4, stdout=b'{"error":"invalid_option"}')

    monkeypatch.setattr(client.ControlledProcessRunner, "run", run)
    with pytest.raises(ValueError, match="invalid_option"):
        client.run_conversion("read_page", [Path("staged.bin")], target, {"page": 2})
    assert attempts == [{"action": "read_page", "inputs": ["staged.bin"], "output": str(target), "options": {"page": 2}}]
    assert not target.exists()
