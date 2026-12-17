from __future__ import annotations

import ctypes
import json
import os
import shutil
import sys
import threading
import time
from contextlib import closing
from pathlib import Path

import pytest

from core.resource_database import db_materials, db_ocr_document
from core.resource_database.db_ocr import DbOcrError, RECOVER_OPERATION, WorkbenchPageOcr
from core.resource_database.db_ocr_document import DocumentOcr
from core.resource_database.db_slice_tool import ANNOTATE, PLAN, READ, SliceVisualReadError, SliceWorksheet
from core.resource_database.desktop_worker import DesktopWorkbenchPort
from core.resource_database.index import DatabaseIndex
from core.resource_database.publication import DatabaseIndexError
from core.yichen_llm_workbench.ocr import (
    OCR_TASK_RESULT_OPERATION, OCR_TASK_START_OPERATION, OCR_TASK_STATUS_OPERATION, WorkbenchOcrError,
)

from tests.test_resource_database_index import (
    EXECUTION, PORT, TARGET, NativeBoundary, StandardTaskSubmitRequest, enqueue, png, run_queued, sha,
)


ROOT = Path(__file__).resolve().parents[1]
RUNTIME = ROOT / "build" / "ocr-runtime-source"
MODEL_ASSETS = ROOT / "build" / "model-assets"
UNKNOWN = "resource_manager.database_ocr_original_unconfirmed"


def _visible_words(text):
    # The bundled recognizer may omit spaces between English words.
    return "".join(text.upper().split())


class ReadbackPort:
    def __init__(self):
        self.started = []
        self.reads = []
        self.task = None
        self.drop_start = False
        self.drop_result = False
        self.fail_start = None
        self.stop_on_result = None

    def ocr_task(self, operation, request):
        if operation == OCR_TASK_START_OPERATION:
            self.started.append(request.copy())
            self.task = {"request_id": request["request_id"], "source_sha256": request["source_sha256"],
                         "task_id": "ocr-original", "state": "succeeded", "model_id": "fixture-model",
                         "execution_kind": "local_ocr"}
            if self.fail_start:
                raise DatabaseIndexError(self.fail_start)
            if self.drop_start:
                raise DatabaseIndexError("resource_manager.workbench_result_unknown", outcome_unknown=True)
            return self.task
        assert operation == OCR_TASK_RESULT_OPERATION and request == {"task_id": "ocr-original"}
        if self.drop_result:
            raise DatabaseIndexError("resource_manager.workbench_result_unknown", outcome_unknown=True)
        if self.stop_on_result is not None:
            self.stop_on_result.set()
        page = {"page_index": 0, "source_sha256": self.task["source_sha256"], "text": "Original OCR output",
                "regions": [], "warnings": []}
        return self.task | {"pages": [page]}

    def recover_ocr_task(self, request, *, task_id):
        self.reads.append(task_id)
        original = self.started[-1]
        assert request["request_id"] == original["request_id"]
        assert request["source_sha256"] == original["source_sha256"] == sha(Path(request["input_path"]).read_bytes())
        return self.task


@pytest.mark.parametrize("loss", ["start", "result"])
def test_lost_ocr_reply_reopens_original_without_a_second_start(tmp_path, loss):
    page = tmp_path / "ocr-page-1-fixture.png"
    page.write_bytes(png())
    port = ReadbackPort()
    setattr(port, f"drop_{loss}", True)
    with pytest.raises(DbOcrError) as failed:
        WorkbenchPageOcr(port, material_root=tmp_path, stop_event=threading.Event())(page, page=1)
    assert failed.value.code == UNKNOWN
    setattr(port, f"drop_{loss}", False)
    recovered = WorkbenchPageOcr(port, material_root=tmp_path, stop_event=threading.Event())
    result = recovered(page, page=1)
    assert result["text"] == "Original OCR output"
    assert result["request_id"] == port.started[0]["request_id"] and len(port.started) == 1
    assert port.reads == [None if loss == "start" else "ocr-original"]
    assert (tmp_path / ".ocr-receipt-1.json").is_file()
    recovered.committed(tmp_path, 1)
    assert not (tmp_path / ".ocr-receipt-1.json").exists()


def test_cancel_after_result_does_not_commit_the_page(tmp_path):
    page = tmp_path / "ocr-page-1-fixture.png"
    page.write_bytes(png())
    port = ReadbackPort()
    port.stop_on_result = stop = threading.Event()
    with pytest.raises(DbOcrError) as failed:
        WorkbenchPageOcr(port, material_root=tmp_path, stop_event=stop)(page, page=1)
    assert failed.value.code == "resource_manager.database_cancelled"
    assert json.loads((tmp_path / ".ocr-receipt-1.json").read_text(encoding="utf-8"))["task_id"] == "ocr-original"


@pytest.mark.parametrize("code,can_restart", [
    ("llm.workbench.ocr.model_unavailable", True),
    ("llm.workbench.ocr.worker_outcome_unknown", False),
    ("resource.database_index.ocr_receipt_invalid", False),
])
def test_only_a_confirmed_admission_refusal_allows_a_new_request(tmp_path, code, can_restart):
    page = tmp_path / "ocr-page-1-fixture.png"
    page.write_bytes(png())
    port = ReadbackPort()
    port.fail_start = code
    recognize = WorkbenchPageOcr(port, material_root=tmp_path, stop_event=threading.Event())
    with pytest.raises(DbOcrError) as failed:
        recognize(page, page=1)
    assert failed.value.code == (code if can_restart else UNKNOWN)
    assert (tmp_path / ".ocr-receipt-1.json").exists() is not can_restart
    port.fail_start = None
    recognize(page, page=1)
    assert (len(port.started), port.reads) == ((2, []) if can_restart else (1, [None]))


@pytest.fixture
def pdf_runtime(monkeypatch):
    if not (RUNTIME / "python-runtime" / "pypdfium2").is_dir():
        pytest.skip("packaged PDFium libraries are unavailable")
    monkeypatch.syspath_prepend(str(RUNTIME / "python-runtime"))
    import pypdfium2
    from PIL import Image, ImageDraw, ImageFont

    assert Path(pypdfium2.__file__).resolve().is_relative_to(RUNTIME)
    return pypdfium2, Image, ImageDraw, ImageFont


def _pdf(source, runtime, *, trailing_blank=False):
    pdfium, Image, ImageDraw, ImageFont = runtime
    raw = pdfium.raw
    width, height = 512, 660
    font = ImageFont.truetype(str(RUNTIME / "assets" / "fonts" / "NotoSansSC-VF.ttf"), 48)

    def text(pdf, page, y, value):
        obj = pdfium.PdfObject(raw.FPDFPageObj_NewTextObj(pdf, b"Helvetica", 17), pdf=pdf)
        buffer = ctypes.create_string_buffer(value.encode("utf-16-le") + b"\0\0")
        assert raw.FPDFText_SetText(obj, ctypes.cast(buffer, raw.FPDF_WIDESTRING))
        obj.set_matrix(pdfium.PdfMatrix().translate(54, y))
        page.insert_obj(obj)

    def picture(pdf, page, image, matrix):
        with closing(pdfium.PdfBitmap.from_pil(image)) as bitmap:
            obj = pdfium.PdfImage.new(pdf)
            obj.set_bitmap(bitmap)
            obj.set_matrix(matrix)
            page.insert_obj(obj)

    with closing(pdfium.PdfDocument.new()) as pdf:
        with closing(pdf.new_page(width, height)) as first:
            text(pdf, first, height - 60, "Selectable digital introduction")
            first.gen_content()
        for index, heading in enumerate(("ALPHA NORTH", "CHARLIE SOUTH")):
            with closing(pdf.new_page(width, height)) as page, Image.new("RGB", (width * 2, height * 2), "white") as scan:
                draw = ImageDraw.Draw(scan)
                draw.text((108, 130), heading, font=font, fill="black")
                draw.text((108, 720), "BRAVO RIVER" if index == 0 else "DELTA VALLEY", font=font, fill="black")
                picture(pdf, page, scan, pdfium.PdfMatrix().scale(width, height))
                if index == 0:
                    with Image.new("RGB", (156, 92), (12, 159, 213)) as figure:
                        picture(pdf, page, figure, pdfium.PdfMatrix().scale(156, 92).translate(55, 392))
                    text(pdf, page, 20, "2")  # A selectable footer is not a usable body text layer.
                page.gen_content()
        if trailing_blank:
            with closing(pdf.new_page(width, height)) as blank:
                blank.gen_content()
        pdf.save(str(source))


def test_failed_page_leaves_no_manifest_and_reuses_verified_prefix(tmp_path, pdf_runtime):
    source = tmp_path / "mixed.pdf"
    _pdf(source, pdf_runtime)
    folder = tmp_path / "material"
    calls = []

    def recognize(path, *, page):
        assert path.read_bytes().startswith(b"\x89PNG\r\n\x1a\n")
        calls.append(page)
        if page == 3 and calls.count(3) == 1:
            raise DbOcrError("llm.workbench.ocr.model_unavailable", page=page)
        # The chat-forward contract does not have trustworthy per-line geometry.
        return {"kind": "chat_forward", "text": "Raster-only text", "regions": [], "warnings": []}

    with pytest.raises(DbOcrError, match="model_unavailable"):
        db_materials.prepare(source, folder, ocr_page=recognize)
    assert calls == [2, 3] and not (folder / "manifest.json").exists()
    assert json.loads((folder / "checkpoint.json").read_text(encoding="utf-8"))["completed"] == 2
    first_ocr_unit = folder / "units" / "u00000002.json"
    before = first_ocr_unit.stat().st_mtime_ns
    db_materials.prepare(source, folder, ocr_page=recognize)
    digital, raster, second = db_materials.read_units(folder)
    assert calls == [2, 3, 3] and before == first_ocr_unit.stat().st_mtime_ns
    assert digital["blocks"][0]["text"] == "Selectable digital introduction"
    assert [unit["kind"] for unit in (digital, raster, second)] == ["pdf_text", "pdf_ocr", "pdf_ocr"]
    assert [block["role"] for block in raster["blocks"]] == ["ocr", "figure", "page_facsimile"]
    assert raster["blocks"][1]["region"] and any("no reliable text anchor" in item for item in raster["warnings"])


@pytest.mark.parametrize("damage", ["missing_page", "same_size_image", "missing_merge"])
def test_reorganize_repairs_only_the_affected_pdf_page(tmp_path, pdf_runtime, damage):
    source = tmp_path / "mixed.pdf"
    _pdf(source, pdf_runtime)
    folder = tmp_path / "material"
    captures = []

    def recognize(path, *, page):
        assert path.name.startswith(f"ocr-page-{page}-")
        digest = sha(path.read_bytes())
        captures.append((page, digest))
        return {"text": "Recognized page two" if page == 2 else "", "source_sha256": digest}

    db_materials.prepare(source, folder, ocr_page=recognize)
    manifest = db_materials.read_manifest(folder)
    second, third = db_materials.read_units(folder, start=1)
    healthy = folder / manifest["units"][2]["path"]
    before = healthy.read_bytes(), healthy.stat().st_mtime_ns
    [facsimile] = [block for block in second["blocks"] if block["role"] == "page_facsimile"]
    path = folder / facsimile["path"]
    original = path.read_bytes()
    assert third["blocks"][0]["role"] == "page_facsimile"  # Successful OCR with no readable text.
    initial = captures[:]
    if damage == "missing_page":
        (folder / manifest["units"][1]["path"]).unlink()
    elif damage == "same_size_image":
        path.write_bytes(original[:-1] + bytes([original[-1] ^ 1]))
    else:
        (folder / db_materials.READING_FILENAME).unlink()

    progress = []
    db_materials.prepare(source, folder, ocr_page=recognize, on_progress=lambda *value: progress.append(value))
    assert captures == initial + ([] if damage == "missing_merge" else [initial[0]])
    assert progress == ([(3, 3)] if damage == "missing_merge" else [(1, 3), (2, 3), (3, 3)])
    assert (healthy.read_bytes(), healthy.stat().st_mtime_ns) == before
    assert path.read_bytes() == original
    assert db_materials.read_manifest(folder) == manifest
    reading = (folder / db_materials.READING_FILENAME).read_text(encoding="utf-8")
    assert reading.index("## Page 1") < reading.index("## Page 2") < reading.index("## Page 3")
    assert "Recognized page two" in reading


class DocumentBoundary(NativeBoundary):
    """One standard Task, the real database worker and actual page PNGs. Only the model/port are doubles."""

    def __init__(self, root, file, issue):
        super().__init__(root, file)
        self.issue = issue
        self.requests = []
        self.views = []
        self.proof = []
        self.runtime = "one-authorized-runtime"
        self.terminal = "completed"
        self.terminal_errors = []
        self.refs = []
        self.observations = []

    def call(self, operation, args, *, timeout=None):
        if operation == "runtime_instance_ref":
            return {"runtime_instance_ref": self.runtime}
        if operation == "database_ocr_route":
            assert args == {}
            return {"enabled": False}
        if operation == "database_slice_tool_status":
            self.observations.append(args["external_task_ref"])
            return super().call(operation, args) | {"delivered_attachments": self.proof}
        if operation != "database_slice_task":
            return super().call(operation, args, timeout=timeout)
        task = args["task"]
        if task["operation"] != "llm.task.submit":
            self.observations.append(args["external_task_ref"])
            reply = super().call(operation, args, timeout=timeout)
            if "task" in reply:
                reply["task"]["terminal_disposition"] = self.terminal
            for report in reply.get("reports", ()):
                report["terminal_disposition"] = self.terminal
                report["errors"] = self.terminal_errors
            return reply
        StandardTaskSubmitRequest.model_validate_json(json.dumps(task))
        self.external = args["external_task_ref"]
        self.refs.append(self.external)
        assert self.external.startswith("database_ocr_")
        assert self.external == task["caller_idempotency_key"] == task["external_task_ref"]
        self.requests.append(task["business_input"]["resource_database_ocr"])
        self.ack, self.proof, self.terminal_errors = None, [], []
        self.unavailable_submit = self.issue == "unknown"
        if self.unavailable_submit:
            raise DatabaseIndexError("resource_manager.workbench_result_unknown", outcome_unknown=True)
        if self.issue == "port-refused":
            raise DatabaseIndexError("resource.database_index.ocr_port_unavailable")
        page = self.requests[-1]["first_page"]
        assert self.tool(PLAN, {"starts": []})["outcome"] == "validation_failed"
        assert self.tool("db_ocr_read", {"mode": "image", "image_block": page + 1})["outcome"] == "validation_failed"
        while page:
            args = {"page": page, "text": f"Transcribed scan {page}"}
            assert self.tool("db_ocr_record", args)["outcome"] == "validation_failed"
            view = self.tool("db_ocr_read", {"mode": "image", "image_block": page})
            assert view["outcome"] == "succeeded"
            image = view["attachment"]
            actual = (self.root / image["relative_path"]).read_bytes()
            assert actual.startswith(b"\x89PNG") and sha(actual) == image["sha256"]
            self.views.append(page)
            if page != self.issue:
                self.proof.append({k: image[k] for k in ("attachment_ref", "sha256")})
            if self.issue == "oversized" and page == 3:
                self.terminal = "failed"
                self.terminal_errors = [{"code": "llm.provider_response_too_large",
                                         "sanitized_summary": "Untrusted prose mentions page 99."}]
                break  # A delivered scan without a valid registration still needs OCR.
            result = self.tool("db_ocr_record", args)
            assert result["outcome"] == "succeeded" and result["written_bytes"] > 0
            page = result["result"]["next_page"]
        return {"caller_idempotency_key": self.external, "task_port_ref": PORT, "execution_ref": EXECUTION,
                "admitted": True}


@pytest.mark.parametrize("issue", [None, 3, "unknown", "oversized"])
def test_scan_set_uses_one_standard_task_and_only_resumes_unverified_pages(tmp_path, pdf_runtime, issue):
    source, owner = tmp_path / "mixed.pdf", tmp_path / "owner"
    _pdf(source, pdf_runtime, trailing_blank=True)
    owner.mkdir()
    native = DocumentBoundary(owner, source, issue)
    native.workbench = DesktopWorkbenchPort(native, owner)
    index = DatabaseIndex(owner, native, native.workbench, autostart=False)
    try:
        index.bind(tuple(TARGET.values()), "general")
        assert enqueue(index, "prepare")["accepted"]
        status = run_queued(index, "prepare")
        assert native.requests == [{"first_page": 2, "scan_count": 2}], status
        if issue:
            assert status["status"] == ("interrupted" if issue == "unknown" else "failed")
            if issue != "unknown":
                assert status["ocr_resumable"] is True
                assert "本轮已核实并保存 1 页。待补 1 页，首个是第 3 页。" in status["error"]
                assert ("模型响应超过单次上限" in status["error"]) == (issue == "oversized")
                assert "99" not in status["error"]
            assert not index.prepared_material(*TARGET.values())
            assert not enqueue(index, "slice")["accepted"]
            index.close()
            index = DatabaseIndex(owner, native, native.workbench, autostart=False)
            native.issue, native.terminal = None, "completed"
            assert enqueue(index, "prepare")["accepted"]
            status = run_queued(index, "prepare")
            if issue == "unknown":
                assert status["recovery"] == "reconcile_original" and not native.views and len(native.requests) == 1
                assert "ocr_resumable" not in status
                return
            assert native.requests[1:] == [{"first_page": 3, "scan_count": 1}]
        assert status["status"] == "completed" and native.ack == "accepted", status
        assert native.views == ([2, 3, 3] if issue else [2, 3])
        material = index.prepared_material(*TARGET.values())
        units = list(db_materials.read_units(material))
        assert [row["page"] for row in units] == [1, 2, 3, 4]
        for page in (2, 3):
            assert f"Transcribed scan {page}" in json.dumps(units[page - 1])
        assert native.publish_count == 0
    finally:
        index.close()


@pytest.mark.parametrize("invalid_page", ["undelivered", "changed_draft"])
def test_failed_release_is_recovered_after_stopping_before_collect(tmp_path, pdf_runtime, monkeypatch, invalid_page):
    class PowerLoss(BaseException):
        pass

    def before_collect(*_):
        raise PowerLoss()

    source, owner = tmp_path / "mixed.pdf", tmp_path / "owner"
    _pdf(source, pdf_runtime)
    owner.mkdir()
    native = DocumentBoundary(owner, source, 3 if invalid_page == "undelivered" else None)
    native.terminal = "failed"
    native.workbench = DesktopWorkbenchPort(native, owner)
    index = DatabaseIndex(owner, native, native.workbench, autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"] == [TARGET]
        with monkeypatch.context() as patch:
            patch.setattr(DocumentOcr, "_collect_released", before_collect)
            with pytest.raises(PowerLoss):
                run_queued(index, "prepare")
        [journal] = (owner / "work").glob("**/ocr-document/database_ocr_*/receipt.json")
        original = journal.read_bytes()
        receipt = json.loads(original)
        assert receipt["phase"] == "failed" and receipt["tool_release"]["released"] is True
        assert not list(journal.parent.parent.glob("verified-*.json"))
        if invalid_page == "changed_draft":
            invalid = journal.with_name("page-3.json")
            invalid.write_text(json.dumps(json.loads(invalid.read_bytes()) | {"sha256": "0" * 64}))

        index.close()
        native.runtime, native.issue, native.terminal = "cold-runtime", None, "completed"
        native.workbench = DesktopWorkbenchPort(native, owner)
        index = DatabaseIndex(owner, native, native.workbench, autostart=False)
        assert index.status()["items"][0]["prepare"]["ocr_resumable"] is True
        assert not list(journal.parent.parent.glob("verified-*.json"))  # Status cannot run the recovery.
        assert enqueue(index, "prepare")["accepted"] == [TARGET]
        assert run_queued(index, "prepare")["status"] == "completed"
        assert native.requests == [{"first_page": 2, "scan_count": 2}, {"first_page": 3, "scan_count": 1}]
        assert native.views == [2, 3, 3] and native.refs[0] != native.refs[1]
        units = db_materials.read_units(index.prepared_material(*TARGET.values()))
        assert [unit["ocr"]["request_id"] for unit in units[1:]] == native.refs
        assert journal.read_bytes() == original
    finally:
        index.close()


def test_original_ocr_confirmation_is_per_source_and_dies_with_queue_owner(tmp_path, pdf_runtime):
    source, owner = tmp_path / "mixed.pdf", tmp_path / "owner"
    _pdf(source, pdf_runtime)
    owner.mkdir()

    class TwoItems(DocumentBoundary):
        def call(self, operation, args, *, timeout=None):
            reply = super().call(operation, args, timeout=timeout)
            if operation == "catalog":
                items = reply["resources"][0]["items"]
                items.append(items[0] | {"item_id": "another-pdf"})
            return reply

    native = TwoItems(owner, source, 3)
    index = None

    def open_index(runtime):
        nonlocal index
        if index is not None:
            index.close()
        native.runtime = runtime
        native.workbench = DesktopWorkbenchPort(native, owner)
        index = DatabaseIndex(owner, native, native.workbench, autostart=False)

    def prepare_state():
        return index.status()["items"][0]["prepare"]

    def confirm(job_id, *others):
        return index.invoke("database_enqueue", {"phase": "prepare", "items": [TARGET | {"original_job_id": job_id},
                                                                              *others]})

    open_index("first-runtime")
    try:
        assert enqueue(index, "prepare")["accepted"] == [TARGET]
        assert run_queued(index, "prepare")["status"] == "failed"  # Page 2 has a verified result.
        native.issue = "unknown"
        assert enqueue(index, "prepare")["accepted"] == [TARGET]
        assert run_queued(index, "prepare")["recovery"] == "reconcile_original"
        [pending] = index.status()["unresolved"]
        assert not confirm(pending["job_id"])["accepted"]
        original = native.refs[-1]
        [journal] = (owner / "work").glob(f"**/ocr-document/{original}/receipt.json")
        old = journal.read_bytes()
        observations = native.observations[:]

        native.issue = None
        open_index("second-runtime")
        state = prepare_state()
        assert state["recovery"] == "fresh_only" and state["job_id"] == pending["job_id"]
        assert not enqueue(index, "prepare")["accepted"]
        assert not confirm("a" * 32)["accepted"]
        other = TARGET | {"item_id": "another-pdf"}
        approved = confirm(state["job_id"], other | {"original_job_id": state["job_id"]})
        assert approved["accepted"] == [TARGET]
        assert [row["item_id"] for row in approved["rejected"]] == ["another-pdf"]

        open_index("third-runtime")
        state = prepare_state()
        assert state["recovery"] == "fresh_only"
        with index._db() as db:
            assert db.execute("SELECT COUNT(*) FROM jobs WHERE status='queued'").fetchone()[0] == 0
        assert not confirm(pending["job_id"])["accepted"]  # A stale dialog cannot authorize the newer queue item.
        assert len(native.requests) == 2 and native.observations == observations
        assert confirm(state["job_id"])["accepted"] == [TARGET]
        assert run_queued(index, "prepare")["status"] == "completed"
        assert native.requests == [{"first_page": 2, "scan_count": 2},
                                   {"first_page": 3, "scan_count": 1}, {"first_page": 3, "scan_count": 1}]
        assert native.views == [2, 3, 3] and original not in native.observations[len(observations):]
        units = db_materials.read_units(index.prepared_material(*TARGET.values()))
        assert [unit["ocr"]["request_id"] for unit in units[1:]] == [native.refs[0], native.refs[-1]]
        assert any(row["job_id"] == pending["job_id"] for row in index.status()["unresolved"])
        assert journal.read_bytes() == old
    finally:
        index.close()


def test_confirmed_ocr_never_applies_to_changed_source_bytes(tmp_path, pdf_runtime):
    source, owner = tmp_path / "mixed.pdf", tmp_path / "owner"
    _pdf(source, pdf_runtime)
    owner.mkdir()
    native = DocumentBoundary(owner, source, "unknown")
    index = DatabaseIndex(owner, native, DesktopWorkbenchPort(native, owner), autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["recovery"] == "reconcile_original"
        native.runtime, native.issue = "new-runtime", None
        state = index.status()["items"][0]["prepare"]
        assert state["recovery"] == "fresh_only"
        assert index.invoke("database_enqueue", {"phase": "prepare", "items": [
            TARGET | {"original_job_id": state["job_id"]}]})["accepted"]
        source.write_bytes(source.read_bytes() + b"\n")
        state = run_queued(index, "prepare")
        assert state["status"] == "failed" and "原文件或资源项已变化" in state["error"]
        assert len(index.status()["unresolved"]) == 1
        assert len(native.requests) == 1 and not native.views
        assert not index.prepared_material(*TARGET.values())
    finally:
        index.close()


def test_ocr_port_unavailable_is_a_refused_submit_not_a_phantom_original(tmp_path, pdf_runtime):
    source, owner = tmp_path / "mixed.pdf", tmp_path / "owner"
    _pdf(source, pdf_runtime)
    owner.mkdir()
    native = DocumentBoundary(owner, source, "port-refused")
    native.workbench = DesktopWorkbenchPort(native, owner)
    index = DatabaseIndex(owner, native, native.workbench, autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "failed"
        [journal] = (owner / "work").glob("**/ocr-document/database_ocr_*/receipt.json")
        assert json.loads(journal.read_bytes())["phase"] == "refused"
        assert not native.workbench._worksheets and not native.observations and not native.views
        native.issue = None
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        assert len(native.refs) == 2 and native.refs[0] != native.refs[1]
    finally:
        index.close()


def test_later_scan_rejection_names_the_physical_page_before_submit(tmp_path, pdf_runtime, monkeypatch):
    source, owner = tmp_path / "mixed.pdf", tmp_path / "owner"
    _pdf(source, pdf_runtime)
    owner.mkdir()
    native = DocumentBoundary(owner, source, None)
    original = db_ocr_document.image_attachment

    def reject_one(material, block, page):
        if page == 3:
            raise ValueError("no compliant prepared image")
        return original(material, block, page)

    monkeypatch.setattr(db_ocr_document, "image_attachment", reject_one)
    index = DatabaseIndex(owner, native, DesktopWorkbenchPort(native, owner), autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"]
        status = run_queued(index, "prepare")
        assert status["status"] == "failed" and "第 3 物理页" in status["error"]
        assert status["done"] == 1 and not native.requests
        assert not list((owner / "work").glob("**/ocr-document/active.json"))
    finally:
        index.close()


def test_interrupted_pdf_repair_reports_physical_page_and_recovers_original(tmp_path, pdf_runtime, monkeypatch):
    source = tmp_path / "mixed.pdf"
    _pdf(source, pdf_runtime, trailing_blank=True)
    owner = tmp_path / "owner"
    owner.mkdir()
    native = NativeBoundary(owner, source)
    port = ReadbackPort()
    workbench = DesktopWorkbenchPort(native, owner)
    monkeypatch.setattr(workbench, "ocr_task", port.ocr_task)
    monkeypatch.setattr(workbench, "recover_ocr_task", port.recover_ocr_task)
    index = DatabaseIndex(owner, native, workbench, autostart=False)
    try:
        index.bind(tuple(TARGET.values()), "general")
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        material = index.prepared_material(*TARGET.values())
        assert material is not None
        published = db_materials.read_manifest(material)
        for metadata in published["units"][1:3]:
            path = material / metadata["path"]
            payload = path.read_bytes()
            assert b"Original OCR output" in payload
            path.write_bytes(payload.replace(b"Original OCR output", b"Damaged! OCR output"))
        last = material / published["units"][3]["path"]
        before = last.read_bytes(), last.stat().st_mtime_ns

        port.drop_start = True
        assert enqueue(index, "prepare")["accepted"]
        failed = run_queued(index, "prepare")
        assert (failed["status"], failed["done"], failed["total"]) == ("failed", 1, 4)
        assert json.loads((material / "checkpoint.json").read_bytes())["completed"] == 4
        pending = material / ".ocr-receipt-2.json"
        assert json.loads(pending.read_bytes())["task_id"] is None
        assert index.prepared_material(*TARGET.values()) is None
        assert not enqueue(index, "slice")["accepted"]

        index.close()
        index = DatabaseIndex(owner, native, workbench, autostart=False)
        port.drop_start = False
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        assert [int(row["request_id"].split("-")[2]) for row in port.started] == [2, 3, 2, 3]
        assert port.reads == [None]
        assert port.started[0]["source_sha256"] == port.started[2]["source_sha256"]
        assert not list(material.glob(".ocr-receipt-*.json"))
        assert (last.read_bytes(), last.stat().st_mtime_ns) == before
        assert index.prepared_material(*TARGET.values()) == material
        assert [row["page"] for row in db_materials.read_units(material)] == [1, 2, 3, 4]
    finally:
        index.close()


def test_pdf_ignores_files_beyond_the_committed_page_boundary(tmp_path, pdf_runtime):
    source = tmp_path / "mixed.pdf"
    _pdf(source, pdf_runtime)
    folder = tmp_path / "material"
    calls = []

    def recognize(path, *, page):
        calls.append(page)
        return {"text": f"Recognized physical page {page}"}

    db_materials.prepare(source, folder, ocr_page=recognize)
    manifest = db_materials.read_manifest(folder)
    checkpoint = folder / "checkpoint.json"
    checkpoint.write_text(json.dumps(json.loads(checkpoint.read_bytes()) | {"completed": 2}), encoding="utf-8")
    (folder / "manifest.json").unlink()
    page = folder / manifest["units"][1]["path"]
    page.write_text(json.dumps(json.loads(page.read_bytes()) | {"page": 3}), encoding="utf-8")

    db_materials.prepare(source, folder, ocr_page=recognize)
    assert calls == [2, 3, 2, 3]
    assert [row["page"] for row in db_materials.read_units(folder)] == [1, 2, 3]


class OcrNativeBoundary(NativeBoundary):
    """Only the Tauri IPC/identity boundary is doubled; OCR runs through its real owner."""

    def __init__(self, root, source, manager):
        super().__init__(root, source)
        self.manager = manager
        self.starts, self.recoveries, self.results = [], [], {}
        self.drop_page = None
        self.lost = None

    def call(self, operation, args, *, timeout=None):
        if operation != "ocr_task":
            return super().call(operation, args, timeout=timeout)
        op, request = args["operation"], args["request"]
        if op in {OCR_TASK_START_OPERATION, RECOVER_OPERATION}:
            assert set(request) == {"request_id", "input_path", "source_sha256"}
            path = self.root / request["input_path"]
            assert path.is_relative_to(self.root / "work") and sha(path.read_bytes()) == request["source_sha256"]
            page = int(request["request_id"].split("-")[2])
            if op == RECOVER_OPERATION:
                original = args.get("original_task_id")
                if original is not None:
                    status = self.manager.status({"task_id": original})
                else:
                    [status] = [row for row in self.manager.list_recent({"limit": 100})["tasks"]
                                if row["request_id"] == request["request_id"]]
                self.recoveries.append((page, status["task_id"]))
                return status
            self.starts.append(page)
            try:
                result = self.manager.start_task(request | {"input_path": str(path)})
            except WorkbenchOcrError as error:
                raise DatabaseIndexError(error.code) from error
            if self.drop_page == page:
                self.lost = result["task_id"]
                raise DatabaseIndexError("resource_manager.workbench_result_unknown", outcome_unknown=True)
            return result
        if op == OCR_TASK_STATUS_OPERATION:
            return self.manager.status(request)
        assert op == OCR_TASK_RESULT_OPERATION
        result = self.manager.result(request)
        self.results[request["task_id"]] = result
        return result


@pytest.mark.skipif(os.environ.get("YICHEN_TEST_REAL_RESOURCE_OCR") != "1", reason="opt-in local PP-OCR validation")
def test_mixed_resource_real_pp_ocr_reaches_paged_slice_material(tmp_path, pdf_runtime, monkeypatch):
    from core.llm_core.ocr.furnace import FurnaceOcrOwner
    from core.llm_core.ocr.registry import PP_OCR_MODEL_ID, WorkbenchOcrRegistry
    from core.yichen_llm_workbench.ocr_tasks import WorkbenchOcrTaskManager
    from core.yichen_llm_workbench.v2.furnace_ocr import FurnaceOcrRegistry
    from tests.beichen_hub.test_furnace_private import _setup
    from tests.beichen_hub.test_furnace_workbench_consumer import _Relay

    artifacts = Path(os.environ["YICHEN_ARTIFACT_EVIDENCE"])
    monkeypatch.setenv("PADDLE_PDX_CACHE_HOME", str(tmp_path / "paddlex"))
    monkeypatch.setenv("PADDLE_PDX_DISABLE_MODEL_SOURCE_CHECK", "True")
    monkeypatch.setenv("HF_HUB_OFFLINE", "1")
    monkeypatch.delenv("YICHEN_ENABLE_DEEPSEEK_OCR_GPU", raising=False)
    # Source bootstrap for the same worker implementation and existing packaged libraries.
    launcher = tmp_path / "source-ocr-worker.py"
    launcher.write_text(f"import sys\nsys.path.insert(0, {str(ROOT)!r})\n"
                        "from core.llm_core_ocr_worker_bootstrap import worker_main\n"
                        f"raise SystemExit(worker_main(['--ocr-runtime-root', {str(RUNTIME)!r}]))\n", encoding="utf-8")
    registry = WorkbenchOcrRegistry(ROOT, ocr_runtime_root=RUNTIME, model_asset_root=MODEL_ASSETS,
                                    worker_program=sys.executable, worker_script=launcher,
                                    credential_root=tmp_path / "ocr-credentials")
    local_model_owner = FurnaceOcrOwner(registry)
    events = []
    owner, _, gateway, checkpoint, external_calls, _ = _setup(
        tmp_path, monkeypatch, [], stub=False, ocr_owner=local_model_owner, process_observer=events.append,
    )
    relay = _Relay(owner, checkpoint)
    adapter = FurnaceOcrRegistry(relay.transport)
    original_data = tmp_path / "owner-data"
    manager = WorkbenchOcrTaskManager(original_data / "workbench" / "ocr_state", adapter,
                                     owns_registry=False, frozen_registry=True)
    index = None
    try:
        local_model_owner.start()
        assert local_model_owner._prepared.wait(180), "existing PP-OCR runtime did not finish its capability check"
        catalog = local_model_owner.catalog()
        [engine] = [row for row in catalog["models"] if row["model_id"] == PP_OCR_MODEL_ID]
        assert engine["availability"] == "available", engine
        manager.start()
        assert manager.settings_snapshot()["enabled"] is True

        root = original_data / "workspaces" / "fixture-workspace" / "database-index"
        root.mkdir(parents=True)
        source = tmp_path / "mixed.pdf"
        _pdf(source, pdf_runtime)
        digest = sha(source.read_bytes())
        native = OcrNativeBoundary(root, source, manager)
        native.drop_page = 3
        index = DatabaseIndex(root, native, DesktopWorkbenchPort(native, root), autostart=False)
        index.bind(tuple(TARGET.values()), "general")
        assert enqueue(index, "prepare")["accepted"]
        assert not enqueue(index, "slice")["accepted"]
        stopped = run_queued(index, "prepare")
        assert stopped["status"] == "failed" and (stopped["done"], stopped["total"]) == (2, 3)
        assert native.starts == [2, 3] and native.lost
        assert index.prepared_material(*TARGET.values()) is None
        [material] = (root / "work").glob("*/pdf/*/material")
        assert not (material / "manifest.json").exists() and not (material / "units" / "u00000003.json").exists()
        first_unit = material / "units" / "u00000002.json"
        prefix = first_unit.stat().st_mtime_ns
        original_receipt = (material / ".ocr-receipt-3.json").read_bytes()
        pending = json.loads(original_receipt)
        assert pending["task_id"] is None, "the real task was accepted but the resource caller lost the start reply"
        deadline = time.monotonic() + 100
        while (original := manager.status({"task_id": native.lost}))["state"] in {"queued", "running"}:
            assert time.monotonic() < deadline, "the original PP-OCR job did not settle"
            time.sleep(.2)
        assert original["state"] == "succeeded" and original["request_id"] == pending["request_id"]

        index.close()
        manager.stop()
        backup = shutil.copytree(original_data, tmp_path / "cold-snapshot")
        restored = shutil.copytree(backup, tmp_path / "restored-data")
        material = restored / material.relative_to(original_data)
        root = restored / root.relative_to(original_data)
        first_unit = material / "units" / "u00000002.json"
        assert (material / ".ocr-receipt-3.json").read_bytes() == original_receipt
        manager = WorkbenchOcrTaskManager(restored / "workbench" / "ocr_state", adapter,
                                         owns_registry=False, frozen_registry=True)
        manager.start()
        assert manager.status({"task_id": native.lost})["request_id"] == pending["request_id"]
        native.root, native.manager = root, manager
        index = DatabaseIndex(root, native, DesktopWorkbenchPort(native, root), autostart=False)
        assert index.status()["items"][0]["prepare"] == stopped
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        assert native.starts == [2, 3] and native.recoveries == [(3, native.lost)]
        assert first_unit.stat().st_mtime_ns == prefix and sha(source.read_bytes()) == digest
        assert not list(material.glob(".ocr-receipt-*.json"))
        assert index.prepared_material(*TARGET.values()) == material

        units = db_materials.read_units(material)
        assert [row["kind"] for row in units] == ["pdf_text", "pdf_ocr", "pdf_ocr"]
        assert units[2]["ocr"]["task_id"] == native.lost
        for unit in units[1:]:
            assert unit["ocr"]["kind"] == "local_ocr" and unit["ocr"]["regions"]
            receipt = native.results[unit["ocr"]["task_id"]]
            assert receipt["resource_limit_enforced"] is True and receipt["model_id"] == PP_OCR_MODEL_ID
            assert (unit["ocr"]["request_id"], unit["ocr"]["source_sha256"]) == (
                receipt["request_id"], receipt["source_sha256"])
            [facsimile] = [row for row in unit["blocks"] if row["role"] == "page_facsimile"]
            assert sha((material / facsimile["path"]).read_bytes()) == receipt["source_sha256"]

        sheet = SliceWorksheet(material, db_materials.read_manifest(material), root / "worksheet")
        pages, _ = sheet.run(READ, {"mode": "units"})
        sheet.run(PLAN, {"starts": [{"start_block": row["first_block"], "title": row["source_label"]}
                                     for row in pages["units"]], "commit": True})
        sheet.run(ANNOTATE, {"rows": [{"slice_id": f"s{i}", "summary": f"Synthetic page {i}"} for i in range(1, 4)]})
        view, _ = sheet.run(READ, {"mode": "material", "slice_id": "s2"})
        [figure] = [row for row in view["blocks"] if row["role"] == "figure"]
        before = " ".join(row.get("text", "").upper() for row in view["blocks"] if row["block"] < figure["block"])
        after = " ".join(row.get("text", "").upper() for row in view["blocks"] if row["block"] > figure["block"])
        assert "ALPHANORTH" in _visible_words(before) and "BRAVORIVER" in _visible_words(after)
        with pytest.raises(SliceVisualReadError):
            sheet.result()
        image_receipts = set()
        for i in (2, 3):
            blocks, _ = sheet.run(READ, {"mode": "material", "slice_id": f"s{i}"})
            for row in blocks["blocks"]:
                if row["type"] == "image":
                    _, attachment = sheet.image({"mode": "image", "image_block": row["block"], "slice_id": f"s{i}"})
                    image_path = material / attachment["relative_path"]
                    assert sha(image_path.read_bytes()) == attachment["sha256"]
                    image_receipts.add((attachment["attachment_ref"], attachment["sha256"]))
                    if row["role"] == "figure":
                        with pdf_runtime[1].open(image_path) as image:
                            assert image.convert("RGB").getpixel((image.width // 2, image.height // 2)) == (12, 159, 213)
        # Synthetic delivery evidence here checks the slicing consumer only, not a model read.
        sliced = sheet.result(image_receipts)["slices"]
        assert "Selectable digital introduction" in sliced[0]["text"]
        assert "CHARLIESOUTH" in _visible_words(sliced[2]["text"]) and "DELTAVALLEY" in _visible_words(sliced[2]["text"])
        assert all(not row.get("images") or row["unit_range"]["start"] for row in sliced)
        submits = [wire for action, wire in relay.requests if action == "submit"]
        assert len(submits) == 2 and all(wire["operation"] == "ocr" for wire in submits)
        queued = [event for event in events if event["stage"] == "task.channel_queued"]
        assert len(queued) == 2 and all(event["model_id"] == PP_OCR_MODEL_ID for event in queued)
        assert external_calls.empty() and native.publish_count == 0
        assert not any((root / "incoming").iterdir()) and registry.active_worker_count == 0
        (artifacts / "resource-database-real-ocr.json").write_text(json.dumps({
            "source_sha256": digest, "engine": engine["engine_version"],
            "ocr_starts_by_source_page": native.starts, "original_recoveries": native.recoveries,
            "furnace_physical_submissions": len(submits), "provider_calls": 0, "publish_count": native.publish_count,
            "furnace_tasks": [{key: row[key] for key in ("task_id", "request_id", "model_id", "channel_id")}
                              for row in queued],
            "cold_restore": {"checkpoint_sha256": sha(original_receipt),
                             "original_task_id": native.lost, "original_request_id": pending["request_id"],
                             "result_reopened_from_restored_workbench_state": True,
                             "completed_page_not_reprocessed": first_unit.stat().st_mtime_ns == prefix},
            "failed_checkpoint": {"done": stopped["done"], "total": stopped["total"], "error": stopped["error"]},
            "pages": [{"page": row["page"], "kind": row["kind"],
                       "ocr": {key: value for key, value in row.get("ocr", {}).items() if key != "regions"},
                       "text": sliced[i]["text"], "images": sliced[i]["images"]} for i, row in enumerate(units)],
            "boundary": "Source-only resource and Workbench/Furnace owners with real PP-OCR; Tauri and model delivery doubled.",
        }, ensure_ascii=False, indent=2), encoding="utf-8")
    finally:
        if index is not None:
            index.close()
        manager.stop()
        adapter.stop()
        owner.close()
        gateway.stop()
        local_model_owner.stop()
