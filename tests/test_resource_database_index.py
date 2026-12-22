import base64
import hashlib
import io
import json
import random
import shutil
import struct
import sys
import threading
import time
import zlib
from concurrent.futures import ThreadPoolExecutor
from zipfile import ZipFile

import pytest

from core.resource_database import db_materials, db_slice_tool
from core.resource_database import db_material_convert
from core.resource_database.db_material_pdf import _ocr_result
from core.resource_database.db_collections import DatabaseCollections
from core.resource_database.db_images import IMAGE_PAGE_BYTES, MAX_VISION_BYTES
from core.resource_database.db_ocr import RECOVER_OPERATION
from core.resource_database.db_slice_tool import ANNOTATE, PLAN, READ
from core.resource_database.desktop_worker import DesktopDatabaseWorker, DesktopWorkbenchPort
from core.resource_database.index import DatabaseIndex, SOURCE_CHANGED
from core.resource_database.local_material import KnowledgeMaterialReader
from core.resource_database.publication import DatabaseIndexError
from core.resource_database.settings import default_database_settings, load_database_settings, save_database_settings
from core.resource_database.task_receipt import PORT
from core.yichen_llm_workbench.ocr import OCR_TASK_START_OPERATION
from core.yichen_llm_workbench.sidecar_protocol import SIDECAR_MAX_HOST_PAYLOAD_BYTES
from core.yichen_llm_workbench.v2.budget import BudgetLimitVector
from core.yichen_llm_workbench.v2.standard_port_contracts import (
    StandardTaskGetRequest,
    StandardTaskSubmitRequest,
    StandardTaskTerminalReportAckRequest,
    StandardTaskTerminalReportPullRequest,
)


TARGET = {"entry_id": "fixture-package", "resource_id": 17, "item_id": "source-doc"}
EXECUTION = "task:" + "a" * 64
REPORT = "terminal-report:" + "b" * 64
RUN = "run_" + "c" * 32


def sha(data):
    return hashlib.sha256(data).hexdigest()


def png():
    def chunk(kind, data):
        value = kind + data
        return struct.pack(">I", len(data)) + value + struct.pack(">I", zlib.crc32(value))

    # Three different rendered colors that are not named by the caption.
    rgb = b"\x00\xff\x00\x00\x00\xff\x00\x00\x00\xff"
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", 3, 1, 8, 2, 0, 0, 0))
            + chunk(b"IDAT", zlib.compress(rgb)) + chunk(b"IEND", b""))


def docx(path, image, extension="png"):
    with ZipFile(path, "w") as document:
        document.writestr("[Content_Types].xml", """<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"/>""")
        document.writestr("word/document.xml", """<w:document
            xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
            <w:body><w:p><w:r><w:t>Before figure.</w:t></w:r></w:p>
            <w:p><w:r><w:drawing><wp:inline><wp:docPr id="1" name="Fixture" descr="Layout reference"/>
            <a:graphic><a:graphicData><a:blip r:embed="rIdImage"/></a:graphicData>
            </a:graphic></wp:inline></w:drawing></w:r></w:p>
            <w:p><w:r><w:t>After figure.</w:t></w:r></w:p></w:body></w:document>""")
        document.writestr("word/_rels/document.xml.rels", f"""<Relationships
            xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rIdImage" Target="media/figure.{extension}"
            Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image"/>
            </Relationships>""")
        document.writestr(f"word/media/figure.{extension}", image)


class NativeBoundary:
    """Deterministic authority double; document and Python draft are real fixture bytes."""

    def __init__(self, root, file, *, evidence=True, submit="accepted"):
        self.root, self.file, self.evidence, self.submit = root, file, evidence, submit
        self.projection = sha(b"original source projection")
        self.stamp = "same-source-file"
        self.revision = 2
        self.document = self.stage = self.workbench = self.delivered = self.ack = None
        self.submits = 0
        self.publish_count = 0
        self.inline = None
        self.published_assets = {}
        self.publication_issue = None
        self.passive_probe_unavailable = False
        self.readback = False
        self.copy_polls_before_cancel = 0
        self.halt_release = False
        self.release_waiting = threading.Event()
        self.unavailable_submit = False
        self.on_ack = None

    @property
    def target(self):
        return TARGET | {"credential_revision": self.revision, "relative_ref": self.file.name}

    def call(self, operation, args, *, timeout=None):
        if operation == "catalog":
            item = {"item_id": TARGET["item_id"], "source_labels": [self.file.name], "relative_ref": self.file.name,
                    "item_projection_sha256": self.projection}
            if self.document:
                item.update(publication_head=self.document["section"], database_indexed=True)
            if self.publication_issue is not None:
                item["publication_error"] = self.publication_issue
            return {"resources": [{**TARGET, "package_name": "Fixture", "credential_revision": self.revision,
                                   "items": [item]}]}
        if operation == "inspect_source":
            assert args == self.target
            if timeout is not None and self.passive_probe_unavailable:
                raise DatabaseIndexError("resource_manager.database_source_unavailable")
            return {"stamp": self.stamp, "item_projection_sha256": self.projection}
        if operation == "stage_source_begin":
            assert args["source"] == self.target
            directory = self.root / "incoming" / args["stage_id"]
            directory.mkdir()
            self.stage = directory / f"source{self.file.suffix}"
            self.stage.write_bytes(self.file.read_bytes())
            return {"status": "copying"}
        if operation == "stage_source_poll":
            assert self.stage.exists()
            if args.get("cancel"):
                if self.copy_polls_before_cancel:
                    self.copy_polls_before_cancel -= 1
                    return {"status": "copying"}
                return {"status": "cancelled"}
            return {"status": "completed", "stamp": self.stamp, "item_projection_sha256": self.projection,
                    "source_sha256": sha(self.stage.read_bytes())}
        if operation == "read_publication":
            assert args == TARGET
            if self.readback and self.document is not None:
                data = json.dumps(self.document).encode("utf-8")
                digest = sha(data)
                relative = f"readback/{digest}.json"
                path = self.root / relative
                path.parent.mkdir(exist_ok=True)
                if not path.exists():
                    path.write_bytes(data)
                return {"readback_ref": relative, "readback_sha256": digest,
                        "section_sha256": self.document["section"]["section_sha256"]}
            return self.document
        if operation == "publish_index":
            assert self.ack == "accepted" and not self.halt_release
            assert args["credential_revision"] == self.revision
            assert args["item_projection_sha256"] == self.projection
            assert args["stamp"] == self.stamp
            assert args["source_sha256"] == sha(self.file.read_bytes())
            assert args["expected_previous_section_sha256"] == (
                self.document["section"]["section_sha256"] if self.document else None)
            payload = json.loads((self.root / args["payload_ref"]).read_bytes())
            material = self.root / payload["material_ref"]
            assert (material / "material.md").is_file()
            document = {"source": {"item_id": args["item_id"], "source_sha256": args["source_sha256"]},
                        "indexed_at_unix_ms": self.revision, "classification_id": args["method"],
                        "entries": payload["entries"]}
            section = {field: document[field] for field in ("source", "indexed_at_unix_ms", "classification_id")}
            section.update(section_sha256=sha(json.dumps(document).encode()), entry_count=len(payload["entries"]))
            self.document = {"section": section, "document": document, "credential_revision": self.revision + 1}
            self.published_assets = {}
            for entry in payload["entries"]:
                for ordinal, image in enumerate(entry["attributes"]["yichen_database_slice"]["images"]):
                    original = (material / image["path"]).read_bytes()
                    assert sha(original) == image["sha256"]
                    self.published_assets[entry["node_key"], ordinal] = (image["mime_type"], original)
            self.publish_count += 1
            return {"section": section, "credential_revision": self.revision + 1}
        if operation == "read_publication_image":
            assert self.document is not None
            assert set(args) == {*TARGET, "publication_ref", "slice_id", "image_index", "offset"}
            assert all(args[field] == TARGET[field] for field in TARGET)
            if self.document["section"]["section_sha256"] != args["publication_ref"]:
                return {"status": "publication_changed"}
            asset = self.published_assets.get((args["slice_id"], args["image_index"]))
            if asset is None:
                return None
            mime, body = asset
            start = args["offset"]
            data = body[start:start + IMAGE_PAGE_BYTES]
            end = start + len(data)
            return {"offset": start, "next_offset": end if end < len(body) else None,
                    "mime_type": mime, "data_base64": base64.b64encode(data).decode(),
                    "sha256": sha(body), "total_bytes": len(body)}
        if operation == "runtime_instance_ref":
            return {"runtime_instance_ref": "one-authorized-runtime"}
        if operation == "database_ocr_route":
            assert args == {}
            return {"enabled": True}
        if operation == "database_slice_require":
            return {}
        if operation == "database_slice_tool_status":
            assert args == {"external_task_ref": self.external}
            if self.unavailable_submit:
                return {"released": False, "execution_ref": None, "delivered_attachments": []}
            if self.ack is not None and self.halt_release:
                self.release_waiting.set()
            return {"released": self.ack is not None and not self.halt_release, "execution_ref": EXECUTION,
                    "delivered_attachments": [self.delivered] if self.delivered else []}
        assert operation == "database_slice_task"
        task, external = args["task"], args["external_task_ref"]
        op = task["operation"]
        if op == "llm.task.submit":
            StandardTaskSubmitRequest.model_validate_json(json.dumps(task))
            self.ack = self.delivered = None
            self.external = external
            assert external == task["external_task_ref"] == task["caller_idempotency_key"]
            assert set(args) == {"task", "external_task_ref", "material_ref", "runtime_instance_ref"}
            assert args["runtime_instance_ref"] == getattr(self, "runtime", "one-authorized-runtime")
            assert (self.root / args["material_ref"] / "manifest.json").is_file()
            self.submits += 1
            if self.submit == "lost":
                self.unavailable_submit = True
                raise DatabaseIndexError("resource_manager.workbench_result_unknown", outcome_unknown=True)
            if self.submit == "refused":
                raise DatabaseIndexError("llm.workbench.private_tool.rejected_before_adoption")
            self.unavailable_submit = False
            read = self.tool(READ, {"mode": "material"})
            assert read["written_bytes"] == 0
            plan = self.tool(PLAN, {"starts": [{"start_block": 1, "title": "Part One"}], "commit": True})
            assert plan["written_bytes"] > 0
            annotated = self.tool(ANNOTATE, {"rows": [{"slice_id": "s1", "summary": "Main evidence.", "tags": ["fixture"],
                                                       "attributes": {"topics": ["figure"]}}]})
            assert annotated["result"]["remaining"] == 0
            for unit in db_materials.read_units(self.root / args["material_ref"]):
                for block in unit["blocks"]:
                    if block["type"] == "image":
                        result = self.tool(READ, {"mode": "image", "image_block": 2, "slice_id": "s1"})
                        descriptor = result["attachment"]
                        assert "data_base64" not in result["result"] and "relative_path" not in result["result"]
                        self.inline = (self.root / descriptor["relative_path"]).read_bytes()
                        assert descriptor["sha256"] == sha(self.inline)
                        if self.evidence:
                            self.delivered = {k: descriptor[k] for k in ("attachment_ref", "sha256")}
                            if self.evidence == "wrong":
                                self.delivered["sha256"] = "0" * 64
                            elif self.evidence == "original":
                                self.delivered["sha256"] = result["result"]["visual_rendition"]["source_sha256"]
            return {"caller_idempotency_key": external, "task_port_ref": PORT, "execution_ref": EXECUTION,
                    "admitted": True}
        assert self.external == external and set(args) == {"task", "external_task_ref"}
        if op == "llm.task.get":
            request = StandardTaskGetRequest.model_validate_json(json.dumps(task))
            assert request.execution_ref == EXECUTION
            state = {"execution_ref": EXECUTION, "task_port_ref": PORT, "lifecycle_state": "terminal",
                     "terminal_disposition": "completed"}
            return {"execution_ref": EXECUTION, "task": state}
        if op == "llm.task.terminal-report.pull":
            request = StandardTaskTerminalReportPullRequest.model_validate_json(json.dumps(task))
            assert request.execution_ref == (None if self.unavailable_submit else EXECUTION)
            if self.unavailable_submit:
                return {"reports": []}
            return {"reports": [{"schema_version": "terminal-report.v1", "execution_ref": EXECUTION,
                                 "task_port_ref": PORT, "terminal_disposition": "completed", "report_ref": REPORT,
                                 "external_task_ref": external, "result_summary": "Finished fixture."}]}
        assert op == "llm.task.terminal-report.ack"
        request = StandardTaskTerminalReportAckRequest.model_validate_json(json.dumps(task))
        assert request.report_ref == REPORT
        self.ack = task["disposition"]
        if self.on_ack is not None:
            self.on_ack()
        return {k: task[k] for k in ("report_ref", "disposition", "caller_idempotency_key")} | {"acknowledged": True}

    def tool(self, handler, arguments):
        return self.workbench.execute({"external_task_ref": self.external, "handler": handler, "arguments": arguments})


def enqueue(index, phase, *, rebuild=False):
    args = {"phase": phase, "items": [TARGET]}
    return index.invoke("database_enqueue", args | ({"rebuild": rebuild} if phase == "slice" else {}))


def run_queued(index, phase):
    with index._db(write=True) as db:
        row = db.execute("SELECT * FROM jobs WHERE status='queued' AND phase=? ORDER BY queued_at DESC LIMIT 1",
                         (phase,)).fetchone()
        assert row
        db.execute("UPDATE jobs SET status='running' WHERE job_id=?", (row["job_id"],))
    cancel = threading.Event()
    try:
        index._run(row, cancel)
    except RuntimeError as error:
        index._record_failure(row, error, cancel)
    return index.status()["items"][0][phase]


def test_slice_tool_profiles_cover_metered_native_drafts():
    package, = db_slice_tool.tool_declaration()["packages"]
    limits = {row["handler_ref"]: BudgetLimitVector.from_overrides(**row["reservation"])
              for row in package["reservations"]}
    assert set(limits) == {READ, PLAN, db_slice_tool.NOTES, ANNOTATE}
    for tool in package["tools"]:
        handler = tool["handler_ref"]
        profile = limits[handler]
        assert (profile.database_write_bytes > 0) == (handler != READ)
        io = MAX_VISION_BYTES if handler == READ else profile.database_write_bytes
        assert profile.step_working_set_bytes == SIDECAR_MAX_HOST_PAYLOAD_BYTES + tool["max_result_bytes"] + io


def test_cumulative_slice_plan_cannot_overwrite_the_last_valid_draft(tmp_path, monkeypatch):
    path = tmp_path / "plan.json"
    previous = {"starts": [{"start_block": 1, "title": "Part 1"}]}
    written = db_slice_tool._save_draft(path, previous)
    monkeypatch.setattr(db_slice_tool, "_DRAFT_WRITE_BYTES", written)
    assert db_slice_tool._save_draft(path, previous) == written
    with pytest.raises(db_slice_tool.SliceInputError):
        db_slice_tool._save_draft(path, {"starts": [*previous["starts"], {"start_block": 2, "title": "Part 2"}]})
    assert json.loads(path.read_bytes()) == previous


def test_figures_require_matching_model_receipts_and_bytes_remain_in_place(tmp_path):
    image = png()
    source = tmp_path / "fixture.docx"
    docx(source, image)
    boundary = NativeBoundary(tmp_path, source, evidence=False)
    port = boundary.workbench = DesktopWorkbenchPort(boundary, tmp_path)
    index = DatabaseIndex(tmp_path, boundary, port, autostart=False)
    assert enqueue(index, "prepare") == {"accepted": [TARGET], "rejected": []}
    assert run_queued(index, "prepare")["status"] == "completed"
    assert not boundary.stage.exists()
    index.bind(tuple(TARGET.values()), "general")

    for false_receipt in (False, "wrong"):
        boundary.evidence = false_receipt
        assert enqueue(index, "slice")["accepted"]
        assert run_queued(index, "slice")["status"] == "failed"
        assert boundary.ack == "dropped" and boundary.publish_count == 0
        assert boundary.inline == image

    boundary.evidence = True
    boundary.on_ack = lambda: setattr(boundary, "revision", 3)
    assert enqueue(index, "slice")["accepted"]
    edited = default_database_settings()
    next(method for method in edited["methods"] if method["id"] == "general")["label"] = "New preset name"
    save_database_settings(tmp_path, edited)
    assert run_queued(index, "slice")["status"] == "completed"
    assert boundary.ack == "accepted" and boundary.publish_count == 1
    assert boundary.submits == 3
    record, = boundary.document["document"]["entries"]
    assert record["content_text"] == "Before figure.\n\nAfter figure."
    metadata = record["attributes"]["yichen_database_slice"]
    original, = metadata["images"]
    assert original["sha256"] == sha(image) and original["block"] == 2
    assert original["after_text_parts"] == 1 and original["text_char_offset"] == len("Before figure.")
    assert metadata["image_coverage"] == {"required": 1, "delivered": 1}
    assert metadata["method_profile"]["label"] != "New preset name"
    _, ranked = index._read_publication(tuple(TARGET.values()), None, None)
    assert ranked["slices"][0]["images"] == [original]

    ref = boundary.document["section"]["section_sha256"]
    selector = TARGET | {"method": "general", "publication_ref": ref, "slice_id": "s1"}
    response = index.invoke("database_slice_content", selector | {"kind": "images"})
    item, = response["images"]
    assert item["alt"] == "Layout reference" and "path" not in item
    visible = index.invoke("database_slice_image", selector | {"image_index": 0})
    assert base64.b64decode(visible["data_base64"], validate=True) == image
    assert visible["next_offset"] is None
    assert index.invoke("database_slice_image", selector | {"image_index": 0, "publication_ref": "0" * 64}) == {
        "status": "publication_changed"}

    collections = DatabaseCollections(tmp_path, index)
    collection = collections.invoke("database_collection_create", {"name": "Research"})
    collections.invoke("database_collection_members", collection | {"action": "add", "items": [TARGET]})
    hits = collections.invoke("database_collection_search_page", collection | {
        "mode": "literal", "query": "before figure", "offset": 0, "limit": 5})
    assert hits["total"] == 1 and hits["hits"][0]["publication_ref"] == ref

    boundary.readback = True
    assert index.invoke("database_slices", TARGET)["publication_ref"] == ref
    readback, = (tmp_path / "readback").iterdir()
    readback.write_text('{"forged":true}', encoding="ascii")
    assert index.invoke("database_slices", TARGET) == {"status": "unavailable"}
    index.close()

    restored = shutil.copytree(tmp_path, tmp_path.with_name(tmp_path.name + "-collections-restored"))
    unavailable = NativeBoundary(restored, source)
    reopened = DatabaseIndex(restored, unavailable, None, autostart=False)
    try:
        owner = DatabaseCollections(restored, reopened)
        detail = owner.invoke("database_collection_detail", collection)
        assert detail["id"] == collection["id"] and detail["name"] == "Research"
        assert detail["members"] == [TARGET | {"package_name": "Fixture", "item_name": "fixture.docx",
                                               "available": False}]
        assert owner.invoke("database_collections", {})["collections"] == [
            {"id": collection["id"], "name": "Research", "member_count": 1}]
        assert load_database_settings(restored) == edited
    finally:
        reopened.close()


def test_source_projection_is_frozen_and_unknown_task_never_resubmits(tmp_path):
    source = tmp_path / "fixture.txt"
    source.write_text("A local item for review.", encoding="utf-8")
    owner = tmp_path / "owner"
    owner.mkdir()
    boundary = NativeBoundary(owner, source, submit="lost")
    port = boundary.workbench = DesktopWorkbenchPort(boundary, owner)
    index = DatabaseIndex(owner, boundary, port, autostart=False)
    assert enqueue(index, "prepare")["accepted"]
    assert run_queued(index, "prepare")["status"] == "completed"
    index.bind(tuple(TARGET.values()), "general")
    assert enqueue(index, "slice")["accepted"]
    assert run_queued(index, "slice")["recovery"] == "reconcile_original"
    assert boundary.submits == 1 and boundary.publish_count == 0
    assert not enqueue(index, "slice")["accepted"]
    assert index.invoke("database_reconcile", {"phase": "slice", "items": [TARGET]})["accepted"]
    assert run_queued(index, "slice")["recovery"] == "reconcile_original"
    assert boundary.submits == 1
    [pending] = index.status()["unresolved"]
    [receipt] = (owner / "work").glob(f"**/{pending['job_id']}/slice-runs/{boundary.external}/receipt.json")
    assert json.loads(receipt.read_bytes())["external_task_ref"] == boundary.external
    prepared_ref = index.prepared_material(*TARGET.values()).relative_to(owner)
    index.close()

    backup = shutil.copytree(owner, tmp_path / "cold")
    restored = shutil.copytree(backup, tmp_path / "restored")
    boundary.root = restored
    port = boundary.workbench = DesktopWorkbenchPort(boundary, restored)
    recovered = DatabaseIndex(restored, boundary, port, autostart=False)
    assert recovered.prepared_material(*TARGET.values()) == restored / prepared_ref
    assert recovered.status()["items"][0]["method"] == "general"
    assert recovered.status()["unresolved"] == [pending | {"recovery": "fresh_only"}]
    assert (restored / receipt.relative_to(owner)).read_bytes() == receipt.read_bytes()
    assert recovered.status()["items"][0]["slice"]["recovery"] == "fresh_only"
    assert not recovered.invoke("database_reconcile", {"phase": "slice", "items": [TARGET]})["accepted"]
    assert boundary.submits == 1
    assert enqueue(recovered, "slice")["accepted"]
    boundary.projection = sha(b"other projection, identical file")
    status = run_queued(recovered, "slice")
    assert status["status"] == "failed" and "重新整理" in status["error"]
    assert len(recovered.status()["unresolved"]) == 1
    assert not enqueue(recovered, "slice")["accepted"]
    assert boundary.submits == 1 and boundary.publish_count == 0
    recovered.close()


def test_retired_slice_detaches_only_its_worksheet_and_never_replays(tmp_path):
    class Restarting(NativeBoundary):
        runtime = "one-authorized-runtime"
        interrupted = {}

        def call(self, operation, args, *, timeout=None):
            if operation == "runtime_instance_ref":
                return {"runtime_instance_ref": self.runtime}
            if operation == "database_slice_require":
                return {"runtime_instance_ref": self.runtime, "interrupted_originals": self.interrupted}
            return super().call(operation, args, timeout=timeout)

    source = tmp_path / "fixture.txt"
    source.write_text("Only the original task owns this worksheet.", encoding="utf-8")
    native = Restarting(tmp_path, source, submit="lost")
    port = native.workbench = DesktopWorkbenchPort(native, tmp_path)
    index = DatabaseIndex(tmp_path, native, port, autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        index.bind(tuple(TARGET.values()), "general")
        assert enqueue(index, "slice")["accepted"]
        assert run_queued(index, "slice")["recovery"] == "reconcile_original"
        old = native.external
        receipt, = (tmp_path / "work").glob(f"**/slice-runs/{old}/receipt.json")
        original = receipt.read_bytes()
        assert old in port._worksheets and not enqueue(index, "slice")["accepted"]
        native.runtime = "replacement"
        native.interrupted = {old: "unrelated-runtime"}
        port.require_database_slice_submit()
        assert old in port._worksheets
        assert index.invoke("database_reconcile", {"phase": "slice", "items": [TARGET]})["accepted"]
        assert run_queued(index, "slice")["recovery"] == "fresh_only"
        assert native.submits == 1 and native.ack is None and native.publish_count == 0
        native.interrupted = {old: "one-authorized-runtime"}
        port.require_database_slice_submit()
        assert old not in port._worksheets
        assert receipt.read_bytes() == original
        native.submit = "accepted"
        assert enqueue(index, "slice")["accepted"]
        assert run_queued(index, "slice")["status"] == "completed"
        assert native.external != old and native.submits == 2 and native.publish_count == 1
        assert receipt.read_bytes() == original and not port._worksheets
    finally:
        index.close()


@pytest.mark.parametrize("stage", ["submit", "get", "terminal-report.ack"])
def test_runtime_change_before_dispatch_and_after_adoption_are_not_equivalent(tmp_path, stage):
    class Restarting(NativeBoundary):
        def call(self, operation, args, *, timeout=None):
            if operation == "database_slice_task" and args["task"]["operation"] == "llm.task." + stage:
                if stage == "submit":
                    assert args["runtime_instance_ref"] == "one-authorized-runtime"
                    raise DatabaseIndexError("resource_manager.database_slice_runtime_changed")
                raise DatabaseIndexError("llm.workbench.module_task_interrupted_by_restart")
            return super().call(operation, args, timeout=timeout)

    source = tmp_path / "fixture.txt"
    source.write_text("Keep the original execution attached.", encoding="utf-8")
    native = Restarting(tmp_path, source)
    port = native.workbench = DesktopWorkbenchPort(native, tmp_path)
    index = DatabaseIndex(tmp_path, native, port, autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        index.bind(tuple(TARGET.values()), "general")
        assert enqueue(index, "slice")["accepted"]
        status = run_queued(index, "slice")
        assert native.publish_count == 0 and native.ack is None
        if stage == "submit":
            assert not status["outcome_unknown"] and status["status"] == "failed"
            assert native.submits == 0 and not port._worksheets
        else:
            assert status["outcome_unknown"] and status["recovery"] == "fresh_only"
            assert not index.invoke("database_reconcile", {"phase": "slice", "items": [TARGET]})["accepted"]
            assert native.submits == 1
    finally:
        index.close()


def test_unconfirmed_publication_keeps_cold_handoff_and_never_replays(tmp_path):
    source = tmp_path / "fixture.txt"
    source.write_text("Published body survives a lost acknowledgement.", encoding="utf-8")
    owner = tmp_path / "owner"
    owner.mkdir()

    class LostPublicationReply(NativeBoundary):
        def call(self, operation, args, *, timeout=None):
            reply = super().call(operation, args, timeout=timeout)
            if operation == "publish_index":
                raise DatabaseIndexError("lost_publish_ack", outcome_unknown=True)
            return reply

    authority = LostPublicationReply(owner, source)
    port = authority.workbench = DesktopWorkbenchPort(authority, owner)
    index = DatabaseIndex(owner, authority, port, autostart=False)
    try:
        assert enqueue(index, "prepare")["accepted"]
        assert run_queued(index, "prepare")["status"] == "completed"
        index.bind(tuple(TARGET.values()), "general")
        assert enqueue(index, "slice")["accepted"]
        interrupted = run_queued(index, "slice")
        assert interrupted["outcome_unknown"] and interrupted["recovery"] == "reconcile_original"
        [attempt] = (owner / "work").glob("**/publication-attempt.json")
        handoff = owner / "handoff" / f"{authority.external}.json"
        apply_evidence = {path.relative_to(owner): path.read_bytes() for path in (attempt, handoff)}
        assert json.loads(apply_evidence[attempt.relative_to(owner)]) == {"ingest_id": authority.external}
        assert authority.publish_count == authority.submits == 1
    finally:
        index.close()

    backup = shutil.copytree(owner, tmp_path / "cold")
    restored = shutil.copytree(backup, tmp_path / "restored")
    authority.root = restored
    port = authority.workbench = DesktopWorkbenchPort(authority, restored)
    recovered = DatabaseIndex(restored, authority, port, autostart=False)
    try:
        assert recovered.status()["items"][0]["slice"] == interrupted | {"recovery": "fresh_only"}
        for relative_path, content in apply_evidence.items():
            assert (restored / relative_path).read_bytes() == content
        assert not recovered.invoke("database_reconcile", {"phase": "slice", "items": [TARGET]})["accepted"]
        assert not enqueue(recovered, "slice")["accepted"]
        published = recovered.invoke("database_slices", TARGET)
        assert published["status"] == "ready"
        assert published["publication_ref"] == authority.document["section"]["section_sha256"]
        assert authority.publish_count == authority.submits == 1
    finally:
        recovered.close()


def test_knowledge_slices_unicode_offsets_and_checks_projection_before_reuse(tmp_path):
    unicode_sentence = "Reading \u6f22\u5b57 and \U0001f4a1. "
    original = unicode_sentence * 1000
    source = tmp_path / "fixture.txt"
    source.write_text(original, encoding="utf-8")
    boundary = NativeBoundary(tmp_path, source)
    index = DatabaseIndex(tmp_path, boundary, workbench=None, autostart=False)
    assert enqueue(index, "prepare")["accepted"]
    assert run_queued(index, "prepare")["status"] == "completed"
    reader = KnowledgeMaterialReader(index)
    known = reader.prepare({"target": boundary.target, "run_ref": RUN})
    assert known["status"] == "ready" and reader._worker is None
    args = {"target": boundary.target, "offset": 0, "preparation_ref": known["preparation_ref"]}
    chunks = []
    while args["offset"] is not None:
        result = reader.read(args)
        assert len(result["text"].encode("utf-8")) <= 8192
        chunks.append(result["text"])
        args["offset"] = result["next_offset"]
    prepared = index.prepared_material(*TARGET.values())
    assert "".join(chunks) == (prepared / "material.md").read_text(encoding="utf-8")
    assert original.strip() in "".join(chunks)
    boundary.projection = sha(b"item was replaced")
    assert reader.read(args | {"offset": 0}) == {
        "status": "failed", "preparation_ref": known["preparation_ref"], "code": SOURCE_CHANGED}
    reader.close()
    index.close()


def test_publish_waits_for_original_tool_release(tmp_path):
    source = tmp_path / "fixture.txt"
    source.write_text("A local item with a complete result.", encoding="utf-8")
    boundary = NativeBoundary(tmp_path, source)
    port = boundary.workbench = DesktopWorkbenchPort(boundary, tmp_path)
    index = DatabaseIndex(tmp_path, boundary, port)
    try:
        with index.material_lock:
            assert enqueue(index, "prepare")["accepted"]
        _wait_for_job(index, "prepare", "completed")
        index.bind(tuple(TARGET.values()), "general")
        boundary.halt_release = True
        assert enqueue(index, "slice")["accepted"]
        assert boundary.release_waiting.wait(3)
        assert boundary.ack == "accepted" and boundary.publish_count == 0
        assert index.status()["items"][0]["slice"]["status"] == "running"
        boundary.halt_release = False
        _wait_for_job(index, "slice", "completed")
        assert boundary.publish_count == 1
    finally:
        index.close()


def _wait_for_job(index, phase, status):
    for _ in range(100):
        row = index.status()["items"][0][phase]
        if row["status"] in {status, "failed", "interrupted"}:
            assert row["status"] == status, row
            return
        if index.stop.wait(.04):
            break
    pytest.fail(f"{phase} did not reach {status}")


def test_stage_cancel_waits_for_native_copy_to_stop_before_cleanup(tmp_path):
    source = tmp_path / "fixture.txt"
    source.write_text("A local snapshot.", encoding="utf-8")
    boundary = NativeBoundary(tmp_path, source)
    boundary.copy_polls_before_cancel = 2
    real_call, cancellation = boundary.call, threading.Event()
    index = DatabaseIndex(tmp_path, boundary, None, autostart=False)

    def call(operation, args):
        if operation == "stage_source_begin":
            result = real_call(operation, args)
            cancellation.set()
            return result
        return real_call(operation, args)

    boundary.call = call
    with pytest.raises(DatabaseIndexError):
        with index._stage_source(index._catalog()[tuple(TARGET.values())], cancellation, purpose="database"):
            pytest.fail("cancelled copy cannot become readable")
    assert boundary.copy_polls_before_cancel == 0
    assert not boundary.stage.exists()
    index.close()


def test_oversize_jpeg_uses_exact_vision_rendition_but_publishes_original(tmp_path):
    image = pytest.importorskip("PIL.Image")
    size = 1500, 1200
    with image.frombytes("RGB", size, random.Random(917).randbytes(size[0] * size[1] * 3)) as pixels:
        with image.new("RGB", (400, 400), (20, 40, 240)) as panel:
            pixels.paste(panel, (550, 400))
        exif = image.Exif()
        exif[274] = 6  # Portrait display, landscape encoded raster.
        encoded = io.BytesIO()
        pixels.save(encoded, format="JPEG", quality=100, subsampling=0, exif=exif)
    original = encoded.getvalue()
    assert len(original) > MAX_VISION_BYTES
    source = tmp_path / "fixture.docx"
    docx(source, original, "jpg")
    native = NativeBoundary(tmp_path, source, evidence="original")
    port = native.workbench = DesktopWorkbenchPort(native, tmp_path)
    index = DatabaseIndex(tmp_path, native, port, autostart=False)
    assert enqueue(index, "prepare")["accepted"]
    assert run_queued(index, "prepare")["status"] == "completed"
    index.bind(tuple(TARGET.values()), "general")
    assert enqueue(index, "slice")["accepted"]
    assert run_queued(index, "slice")["status"] == "failed"
    assert native.ack == "dropped" and native.publish_count == 0
    resized = native.inline
    assert resized != original and len(resized) <= MAX_VISION_BYTES
    with image.open(io.BytesIO(resized)) as seen:
        assert seen.format == "JPEG" and 512 <= seen.width < seen.height < 1500
        r, g, b = seen.getpixel((seen.width // 2, seen.height // 2))
        assert r < 40 and g < 65 and b > 210

    native.evidence = True
    assert enqueue(index, "slice")["accepted"]
    assert run_queued(index, "slice")["status"] == "completed"
    assert native.ack == "accepted" and native.publish_count == 1 and native.inline == resized
    assert native.delivered["attachment_ref"] == f"database-image:2:{sha(original)}:{sha(resized)}"
    ref = native.document["section"]["section_sha256"]
    selector = TARGET | {"method": "general", "publication_ref": ref, "slice_id": "s1"}
    published, = index.invoke("database_slice_content", selector | {"kind": "images"})["images"]
    visual = published["model_rendition"]
    assert published["sha256"] == visual["source_sha256"] == sha(original)
    assert (visual["source_width"], visual["source_height"], visual["orientation"]) == (*size, 6)
    assert visual["sha256"] == sha(resized)
    chunks, offset = [], 0
    while offset is not None:
        page = index.invoke("database_slice_image", selector | {"image_index": 0, "offset": offset})
        assert page["sha256"] == sha(original) and page["mime_type"] == "image/jpeg"
        chunks.append(base64.b64decode(page["data_base64"], validate=True))
        offset = page["next_offset"]
    assert b"".join(chunks) == original and len(chunks) > 1
    index.close()


def test_corrupt_previous_publication_and_pre_adoption_refusal_stay_visible(tmp_path):
    source = tmp_path / "fixture.txt"
    source.write_text("Known source with unconfirmed database.", encoding="utf-8")
    native = NativeBoundary(tmp_path, source, submit="refused")
    port = native.workbench = DesktopWorkbenchPort(native, tmp_path)
    index = DatabaseIndex(tmp_path, native, port, autostart=False)
    assert enqueue(index, "prepare")["accepted"]
    assert run_queued(index, "prepare")["status"] == "completed"
    index.bind(tuple(TARGET.values()), "general")
    native.publication_issue = "resource.database_index.section_invalid"
    row = index.status()["items"][0]
    assert row["publication_error"] == native.publication_issue
    assert row["slice"]["status"] == "failed" and not row["has_current_publication"]
    assert not enqueue(index, "slice")["accepted"] and native.submits == 0

    native.publication_issue = None
    assert enqueue(index, "slice")["accepted"]
    assert run_queued(index, "slice")["status"] == "failed"
    assert not port._worksheets and native.submits == 1
    assert index.status()["unresolved"] == []
    index.close()


def test_ocr_start_carries_only_owned_relative_page_locator(tmp_path):
    class Authority:
        def call(self, operation, args, *, timeout):
            assert operation == "ocr_task"
            assert timeout > 60
            return args

    page = tmp_path / "work" / ("a" * 64) / "pdf" / ("b" * 64) / "material" / "ocr-page-1-fixture.png"
    port = DesktopWorkbenchPort(Authority(), tmp_path)
    request = {"input_path": str(page), "request_id": "db-ocr-1-case", "source_sha256": "c" * 64}
    sent = port.ocr_task(OCR_TASK_START_OPERATION, request)
    assert sent == {"operation": OCR_TASK_START_OPERATION,
                    "request": request | {"input_path": page.relative_to(tmp_path).as_posix()}}
    assert port.recover_ocr_task(request, task_id="ocr-original") == (
        sent | {"operation": RECOVER_OPERATION, "original_task_id": "ocr-original"})
    with pytest.raises(DatabaseIndexError):
        port.ocr_task(OCR_TASK_START_OPERATION, request | {"input_path": str(tmp_path / "page.png")})


def _knowledge_worker(root, filename, content):
    root.mkdir()
    source = root / filename
    source.write_text(content, encoding="utf-8")
    authority = NativeBoundary(root, source)
    return DesktopDatabaseWorker(root, authority), authority


def _wait_for_material(worker, args):
    deadline = time.monotonic() + 4
    while time.monotonic() < deadline:
        state = worker.dispatch("knowledge_read_document", args)
        if state["status"] != "preparing":
            return state
        time.sleep(.03)
    pytest.fail("local material did not leave preparation")


def _close_knowledge_worker(worker):
    worker.knowledge.close()
    worker.index.close()
    if worker.knowledge._worker is not None:
        worker.knowledge._worker.join(timeout=3)
        assert not worker.knowledge._worker.is_alive()


def test_long_native_learning_prepare_is_single_effect_and_owner_scoped(tmp_path, monkeypatch):
    first, a = _knowledge_worker(tmp_path / "first", "fixture.txt", "Only owner A has this material.")
    second, b = _knowledge_worker(tmp_path / "second", "fixture.txt", "Only owner B has this material.")
    preparing = threading.Event()
    release = threading.Event()
    actual_prepare = db_materials.prepare
    conversions = []

    def slow_convert(staged, material, **options):
        conversions.append(material)
        preparing.set()
        assert release.wait(35), "test did not release the simulated converter"
        return actual_prepare(staged, material, **options)

    monkeypatch.setattr(db_materials, "prepare", slow_convert)
    passive_first = {"target": a.target, "offset": 0}
    passive_second = {"target": b.target, "offset": 0}
    try:
        with ThreadPoolExecutor(max_workers=1) as requests:
            def request(worker, command, args):
                return requests.submit(worker.dispatch, command, args).result(timeout=2)

            assert request(first, "knowledge_read_document", passive_first)["code"] == "knowledge.local_material_prepare_required"
            assert request(first, "knowledge_local_items", {})[0]["has_standard_material"] is False
            assert not conversions
            begin = {"target": a.target, "run_ref": RUN}
            initial = request(first, "knowledge_prepare_document", begin)
            assert initial["status"] == "preparing" and preparing.wait(2)
            ref = initial["preparation_ref"]
            opened = passive_first | {"preparation_ref": ref}

            # Simulate a conversion still running after the prior foreground
            # gate of 20 seconds. Poll calls each have their own short budget.
            assert not release.wait(20.05)
            status = request(first, "knowledge_read_document", opened)
            assert (status["status"], status["stage"], status["preparation_ref"]) == ("preparing", "converting", ref)
            assert "text" not in status
            assert request(first, "knowledge_prepare_document", begin)["preparation_ref"] == ref
            assert request(first, "knowledge_prepare_document", begin | {"run_ref": "run_" + "d" * 32})["preparation_ref"] == ref
            assert request(second, "knowledge_read_document", passive_second | {"preparation_ref": ref}) == {
                "status": "failed", "preparation_ref": ref, "code": "knowledge.local_material_preparation_unknown"}
            assert len(conversions) == 1
            release.set()
        result = _wait_for_material(first, opened)
        assert result["status"] == "ready" and result["preparation_ref"] == ref
        assert "Only owner A" in result["text"] and "Only owner B" not in result["text"]
        assert first.dispatch("knowledge_prepare_document", begin)["status"] == "ready"
        assert len(conversions) == 1
    finally:
        release.set()
        _close_knowledge_worker(first)
        _close_knowledge_worker(second)


def test_scanned_learning_requires_standard_ocr_and_preserves_failed_run(tmp_path, monkeypatch):
    worker, native = _knowledge_worker(tmp_path / "owner", "scan.pdf", "synthetic scan fixture")
    conversions = []

    def scanned_page(staged, material, **options):
        conversions.append(material)
        assert "ocr_page" not in options
        _ocr_result(None, material, 1, b"")

    monkeypatch.setattr(db_materials, "prepare", scanned_page)
    try:
        begin = {"target": native.target, "run_ref": RUN}
        state = worker.dispatch("knowledge_prepare_document", begin)
        ref = state["preparation_ref"]
        failure = _wait_for_material(worker, {"target": native.target, "offset": 0, "preparation_ref": ref})
        assert failure == {"status": "failed", "preparation_ref": ref, "code": "knowledge.local_material_requires_ocr"}
        assert worker.dispatch("knowledge_prepare_document", begin) == failure
        assert worker.dispatch("knowledge_local_items", {})[0]["has_standard_material"] is False
        assert len(conversions) == 1
    finally:
        _close_knowledge_worker(worker)


def test_durable_knowledge_preparation_does_not_resume_from_passive_poll(tmp_path, monkeypatch):
    worker, native = _knowledge_worker(tmp_path / "owner", "fixture.txt", "Resumable original material.")
    preparing = threading.Event()
    release = threading.Event()
    actual_prepare = db_materials.prepare
    starts = []

    def interrupted_once(staged, material, **options):
        starts.append(material)
        if len(starts) == 1:
            options["on_progress"](2, 4)
            preparing.set()
            assert release.wait(5)
            options["check_running"]()
        return actual_prepare(staged, material, **options)

    monkeypatch.setattr(db_materials, "prepare", interrupted_once)
    replacement = None
    try:
        begin = {"target": native.target, "run_ref": RUN}
        ref = worker.dispatch("knowledge_prepare_document", begin)["preparation_ref"]
        assert preparing.wait(2)
        worker.knowledge.close()
        release.set()
        worker.knowledge._worker.join(timeout=2)
        assert not worker.knowledge._worker.is_alive()
        worker.index.close()
        backup = shutil.copytree(worker.index.path, tmp_path / "cold")
        restored = shutil.copytree(backup, tmp_path / "restored")
        native.root = restored
        replacement = DesktopDatabaseWorker(restored, native)
        query = {"target": native.target, "offset": 0, "preparation_ref": ref}
        assert replacement.dispatch("knowledge_read_document", query) == {
            "status": "preparing", "preparation_ref": ref, "stage": "interrupted", "done": 2, "total": 4}
        assert len(starts) == 1
        assert replacement.dispatch("knowledge_prepare_document", begin | {"run_ref": "run_" + "0" * 32})["preparation_ref"] == ref
        assert "Resumable original" in _wait_for_material(replacement, query)["text"]
        assert replacement.dispatch("knowledge_prepare_document", begin) == {"status": "ready", "preparation_ref": ref}
        native.projection = sha(b"different source after old owner reopens")
        assert replacement.dispatch("knowledge_prepare_document", begin) == {
            "status": "failed", "preparation_ref": ref, "code": SOURCE_CHANGED}
        assert len(starts) == 2
    finally:
        release.set()
        _close_knowledge_worker(worker)
        if replacement is not None:
            _close_knowledge_worker(replacement)


def test_passive_standard_material_status_requires_current_positive_source_proof(tmp_path):
    worker, native = _knowledge_worker(tmp_path / "owner", "fixture.txt", "Material to verify.")
    try:
        assert enqueue(worker.index, "prepare")["accepted"]
        assert run_queued(worker.index, "prepare")["status"] == "completed"
        row, = worker.dispatch("knowledge_local_items", {})
        assert row["has_standard_material"] is True and row["relative_ref"] == native.target["relative_ref"]
        assert row["item_projection_sha256"] == native.projection
        native.passive_probe_unavailable = True
        assert worker.dispatch("knowledge_local_items", {})[0]["has_standard_material"] is None
        native.passive_probe_unavailable = False
        native.stamp = "new-file-under-same-credential"
        assert worker.dispatch("knowledge_local_items", {})[0]["has_standard_material"] is False
    finally:
        _close_knowledge_worker(worker)


def test_stopping_cold_preparation_does_not_leave_its_converter_running(tmp_path, monkeypatch):
    subprocess = db_material_convert.subprocess
    spawn = subprocess.Popen
    started, stop = threading.Event(), threading.Event()
    children = []

    def tracked(*args, **kwargs):
        child = spawn(*args, **kwargs)
        children.append(child)
        started.set()
        return child

    def check_running():
        if stop.is_set():
            raise DatabaseIndexError("resource_manager.database_index_interrupted")

    monkeypatch.setattr(subprocess, "Popen", tracked)
    with ThreadPoolExecutor(max_workers=1) as tasks:
        future = tasks.submit(db_material_convert._run, [sys.executable, "-B", "-c", "import time; time.sleep(15)"],
                              tmp_path, "fixture", check_running=check_running)
        try:
            assert started.wait(3)
        finally:
            stop.set()
        with pytest.raises(DatabaseIndexError):
            future.result(timeout=3)
    child, = children
    assert child.poll() is not None
