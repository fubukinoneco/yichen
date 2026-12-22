"""Owner-local database queue. Only the native resource owner can publish or read a YCR section."""

from __future__ import annotations

import hashlib
import json
import logging
import re
import sqlite3
import stat
import threading
import time
from contextlib import closing, contextmanager
from functools import cache
from pathlib import Path, PurePosixPath
from uuid import uuid4

from . import db_materials
from .db_materials import MaterialError
from .db_ocr import DbOcrError, WorkbenchPageOcr
from .db_ocr_document import DocumentOcr, OcrDocumentIncomplete
from .db_slice import DatabaseSlicer
from .db_slice_tool import EXTERNAL
from .db_visual_rendition import prepare_visual_renditions
from .publication import (KEYS, DatabaseIndexError, ids_of, key_of, project_publication, publication_entries,
                          published_image, published_view, target_key, valid_sha256)
from .settings import effective_max_slice_chars, is_profile_key, load_database_settings, normalize_database_method
from .storage import atomic_json, ordinary, read_verified_json


PUBLIC_COMMANDS = frozenset({"database_status", "database_bind", "database_enqueue", "database_cancel",
                             "database_reconcile", "database_slices", "database_slice_content", "database_slice_image"})
ACTIVE = {"queued", "running", "cancelling"}
LEARNING_FORMATS = frozenset({"docx", "doc", "wps", "pdf", "txt", "mobi", "epub", "azw3",
                              "odt", "rtf", "md", "csv", "html", "htm", "tex"})
SOURCE_CHANGED = "resource_manager.database_source_changed"
CANCELLED = "resource_manager.database_cancelled"
INTERRUPTED = "resource_manager.database_index_interrupted"
SLICE_BUSY = "resource_manager.database_slice_scope_busy"
UNKNOWN = "上次切片结果未确认。只能在原运行存在时复核；不会自动重新提交。"
OCR_UNKNOWN = "原 OCR 任务结果未确认，已保留原记录。"
OCR_FRESH = "原 OCR 工作台实例已退出。可确认发起新整理，仅补未核实的扫描页。"
OCR_CONFIRM = "原 OCR 任务、来源或当前工作台已变化，请刷新状态后再确认。"
SOURCE_UPDATE = "原文件或资源项已变化，请重新整理材料。"
LOG = logging.getLogger(__name__)
_CODE = re.compile(r"[A-Za-z0-9_.-]{1,160}\Z")
_JOB_ID = re.compile(r"[a-f0-9]{32}\Z")
_MAX_READBACK_BYTES = 513 * 1024 * 1024
_SCHEMA = """
CREATE TABLE IF NOT EXISTS bindings (
    entry_id TEXT, resource_id INTEGER, item_id TEXT, method TEXT NOT NULL,
    PRIMARY KEY (entry_id,resource_id,item_id)
);
CREATE TABLE IF NOT EXISTS prepared (
    entry_id TEXT, resource_id INTEGER, item_id TEXT, source_key TEXT NOT NULL,
    format TEXT NOT NULL, sha256 TEXT NOT NULL, stamp TEXT NOT NULL, projection_sha256 TEXT NOT NULL,
    PRIMARY KEY (entry_id,resource_id,item_id)
);
CREATE TABLE IF NOT EXISTS jobs (
    job_id TEXT PRIMARY KEY, entry_id TEXT, resource_id INTEGER, item_id TEXT,
    phase TEXT NOT NULL, method TEXT, source_key TEXT NOT NULL, format TEXT NOT NULL,
    sha256 TEXT, stamp TEXT, projection_sha256 TEXT, status TEXT NOT NULL, queued_at INTEGER NOT NULL,
    error TEXT, done INTEGER, total INTEGER, profile_snapshot TEXT, previous_section TEXT,
    outcome_unknown INTEGER NOT NULL DEFAULT 0, reconcile_only INTEGER NOT NULL DEFAULT 0,
    cancel_requested INTEGER NOT NULL DEFAULT 0, publication_ref TEXT
);
CREATE INDEX IF NOT EXISTS tasks_by_status ON jobs(status,queued_at);
CREATE INDEX IF NOT EXISTS tasks_by_target ON jobs(entry_id,resource_id,item_id,phase,queued_at DESC);
CREATE TABLE IF NOT EXISTS knowledge_preparations (
    preparation_ref TEXT PRIMARY KEY, snapshot_key TEXT NOT NULL,
    status TEXT NOT NULL, stage TEXT, done INTEGER, total INTEGER, sha256 TEXT, code TEXT
);
CREATE INDEX IF NOT EXISTS knowledge_preparations_by_source ON knowledge_preparations(snapshot_key);
CREATE TABLE IF NOT EXISTS knowledge_preparation_runs (
    run_ref TEXT NOT NULL, target_key TEXT NOT NULL, preparation_ref TEXT NOT NULL,
    PRIMARY KEY(run_ref,target_key)
);
"""


def index_key_digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
                          .encode("utf-8")).hexdigest()


def _visible_error(error):
    code = getattr(error, "code", None)
    if code == SOURCE_CHANGED:
        return SOURCE_UPDATE
    if code == "llm.workbench.module_task_interrupted_by_restart":
        return "原工作台已中断。原任务结果未确认，未重发或发布。"
    if isinstance(error, DbOcrError):
        page = f"第 {error.page} 页 " if error.page is not None else ""
        if code == "resource_manager.database_ocr_original_unconfirmed":
            return f"{page}OCR 原任务回执未确认。再次整理先复核原号，不会自动改号重发。"
        if code == "resource_manager.database_ocr_page_image_unavailable":
            return f"第 {error.page} 物理页的扫描图无法按标准交付，未开始本次识别。"
        if isinstance(code, str) and _CODE.fullmatch(code):
            return f"{page}OCR 整理停止（{code}）。"
    detail = getattr(error, "detail", None)
    if isinstance(detail, str) and detail.strip():
        if (code == "resource_manager.database_slice_blocked"
                and "budget_reservation_refused:" in detail and "step_working_set_bytes" in detail):
            return "切片所需的单步工作空间超出预留，任务已停止，未发布新结果。（step_working_set_bytes）"
        return detail.strip()[:600]
    return f"处理失败（{code}）" if isinstance(code, str) and _CODE.fullmatch(code) else "数据库索引处理失败。"


class _Stop:
    def __init__(self, service, job):
        self._service = service
        self._job = job

    def is_set(self):
        return self._service.is_set() or self._job.is_set()

    def wait(self, timeout):
        return self.is_set() or self._job.wait(timeout) or self._service.is_set()


class DatabaseIndex:
    def __init__(self, root: Path, native, workbench, *, autostart=True):
        self.path = root
        self.native = native
        self.workbench = workbench
        self._staged = root / "incoming"
        for name in ("incoming", "work", "handoff"):
            directory = root / name
            directory.mkdir(exist_ok=True)
            if not stat.S_ISDIR(ordinary(directory).st_mode):
                raise ValueError("database owner storage is unavailable")
        self.database = self.path / "index.sqlite3"
        if self.database.exists():
            info = ordinary(self.database)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise ValueError("database job storage is unavailable")
        self.stop, self.wake = threading.Event(), threading.Event()
        self._gate = threading.RLock()
        self.material_lock = threading.Lock()
        self._active = None
        self._live_slice_jobs = set()
        self._confirmed_ocr = {}
        self._slice_ready_at, self._slice_backoff = 0., 2.
        self.slicer = DatabaseSlicer(workbench)
        with closing(sqlite3.connect(self.database)) as db:
            db.executescript(_SCHEMA)
        # No cold queries, ACK or handler resurrection. Source-local prepare
        # checkpoints are durable independently of the old model run.
        self._interrupt_running()
        self.worker = threading.Thread(target=self._work, name="resource-database-index", daemon=True)
        if autostart:
            self.worker.start()

    @contextmanager
    def _db(self, *, write=False):
        with closing(sqlite3.connect(self.database)) as db, db:
            db.row_factory = sqlite3.Row
            db.execute("BEGIN IMMEDIATE" if write else "BEGIN")
            yield db

    def _interrupt_running(self):
        with self._db(write=True) as db:
            db.execute("""UPDATE jobs SET status='interrupted',outcome_unknown=1,reconcile_only=0,error=?
                          WHERE phase='slice' AND (status IN ('running','cancelling') OR
                              (status='queued' AND reconcile_only=1))""", (UNKNOWN,))
            # An explicitly approved preparation already has a staged source binding when queued.
            # The approval itself is live only; claim neither that job nor its Workbench grant on cold open.
            jobs = db.execute("""SELECT * FROM jobs WHERE phase='prepare' AND (status IN ('running','cancelling')
                                 OR (status='queued' AND sha256 IS NOT NULL))""").fetchall()
            for job in jobs:
                pending = job["status"] != "queued" and self._pending_ocr(job) is not None
                unknown = job["outcome_unknown"] or pending
                db.execute("UPDATE jobs SET status='interrupted',outcome_unknown=?,error=? WHERE job_id=?",
                           (unknown, OCR_UNKNOWN if unknown else "材料整理已中断。重试将从已保存的断点继续。",
                            job["job_id"]))

    def close(self):
        self.stop.set()
        self.slicer.close()
        self.wake.set()
        if self.worker.is_alive():
            self.worker.join(timeout=3.0)
        self._interrupt_running()

    def _native_read(self, operation, args, timeout=None):
        if timeout is None:
            return self.native.call(operation, args)
        return self.native.call(operation, args, timeout=timeout)

    def _catalog(self, timeout=None):
        targets = {}
        for package in self._native_read("catalog", {}, timeout)["resources"]:
            completed = frozenset(package.get("database_completed_item_ids", ()))
            for item in package["items"]:
                exact = [ref["relative_ref"] for ref in item.get("source_refs", ()) if ref["role"] == "resource_boundary"]
                labels = item.get("source_labels") or []
                relative = item.get("relative_ref")
                if not relative and item.get("boundary_kind") == "single_file" and len(exact) == 1:
                    relative = exact[0]
                name = (labels[0] if labels else PurePosixPath(relative).name if relative else None) or item["item_id"]
                file_format = PurePosixPath(relative).suffix.lower()[1:] if relative else None
                reason = None
                if package.get("source_issue"):
                    reason, file_format = "资源包来源不可用", None
                elif not relative:
                    reason = "当前资源项不是单文件"
                elif "." + (file_format or "") not in db_materials.SUPPORTED_EXTENSIONS:
                    reason = "暂不支持此格式"
                facts = item.get("script_facts", {})
                row = {"entry_id": package["entry_id"], "resource_id": package["resource_id"],
                       "item_id": item["item_id"], "package_name": package["package_name"],
                       "credential_revision": package["credential_revision"], "item_name": name, "name": name,
                       "relative_ref": relative, "format": file_format, "supported": reason is None, "reason": reason,
                       "source_key": index_key_digest([relative, facts.get("modified_at_unix_ms"), facts.get("total_size_bytes")]),
                       "projection_sha256": item.get("item_projection_sha256"),
                       "database_indexed": item["item_id"] in completed or item.get("database_indexed") is True,
                       "publication_head": item.get("publication_head"),
                       "publication_error": item.get("publication_error")}
                targets[key_of(row)] = row
        return targets

    @staticmethod
    def _native_args(target):
        return {field: target[field] for field in (*KEYS, "credential_revision", "relative_ref")}

    def _source_info(self, target, timeout=None):
        source = self._native_read("inspect_source", self._native_args(target), timeout)
        if not isinstance(source.get("stamp"), str) or not source["stamp"] or not valid_sha256(source.get("item_projection_sha256")):
            raise DatabaseIndexError("resource_manager.database_source_receipt_invalid")
        return source

    @staticmethod
    def _same_source(receipt, row):
        return (receipt["stamp"] == row["stamp"] and
                receipt["item_projection_sha256"] == row["projection_sha256"])

    def _head(self, target):
        head = target["publication_head"]
        if head is None and target["database_indexed"] and target["publication_error"] is None:
            head = self.native.call("publication_head", ids_of(key_of(target)))
        if head is not None and not valid_sha256(head.get("section_sha256")):
            raise DatabaseIndexError("resource_manager.database_publication_unavailable")
        return head

    def _generation(self, key, sha256, file_format):
        if not valid_sha256(sha256) or "." + file_format not in db_materials.SUPPORTED_EXTENSIONS:
            raise DatabaseIndexError("resource_manager.database_material_unavailable")
        return self.path / "work" / sha256 / file_format / index_key_digest(key)

    def _material(self, key, row):
        return self._generation(key, row["sha256"], row["format"]) / "material"

    @staticmethod
    def _binding(db, key):
        row = db.execute("SELECT method FROM bindings WHERE entry_id=? AND resource_id=? AND item_id=?", key).fetchone()
        return row["method"] if row else None

    @staticmethod
    def _job(db, key, phase):
        return db.execute("""SELECT * FROM jobs WHERE entry_id=? AND resource_id=? AND item_id=? AND phase=?
                             ORDER BY queued_at DESC LIMIT 1""", (*key, phase)).fetchone()

    def _ready(self, db, key, target):
        if not target or not target["supported"]:
            return None
        row = db.execute("SELECT * FROM prepared WHERE entry_id=? AND resource_id=? AND item_id=?", key).fetchone()
        if (row and row["source_key"] == target["source_key"] and row["format"] == target["format"]
                and (target["projection_sha256"] is None or row["projection_sha256"] == target["projection_sha256"])
                and valid_sha256(row["sha256"]) and (self._material(key, row) / "manifest.json").is_file()):
            return row
        return None

    def _readable_material(self, key, row):
        material = self._material(key, row)
        try:
            relative = material.relative_to(self.path)
            for parent in (relative, *relative.parents):
                if not stat.S_ISDIR(ordinary(self.path / parent).st_mode):
                    return False
            for filename in ("manifest.json", db_materials.READING_FILENAME):
                info = ordinary(material / filename)
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or info.st_size < 1:
                    return False
        except (OSError, ValueError):
            return False
        return True

    def local_items(self):
        deadline = time.monotonic() + 1.75
        targets = self._catalog(timeout=1.25)
        checked = []
        with self._db() as db:
            for key, target in targets.items():
                if target["format"] in LEARNING_FORMATS:
                    checked.append((key, target, self._ready(db, key, target)))
        items = []
        for key, target, candidate in checked:
            has_material = False
            if candidate is not None:
                left = deadline - time.monotonic()
                has_material = None
                if left > 0:
                    try:
                        info = self._source_info(target, timeout=left)
                        has_material = self._same_source(info, candidate) and self._readable_material(key, candidate)
                    except (KeyError, OSError, RuntimeError, TypeError, ValueError):
                        pass
            items.append(ids_of(key) | {"title": target["item_name"], "package_name": target["package_name"],
                       "kind": target["format"], "credential_revision": target["credential_revision"],
                       "relative_ref": target["relative_ref"], "item_projection_sha256": target["projection_sha256"],
                       "has_standard_material": has_material})
        return items

    def prepared_material(self, entry_id, resource_id, item_id, *, expected_source=None):
        key = target_key(ids_of((entry_id, resource_id, item_id)))
        target = self._catalog().get(key)
        if not target or (expected_source is not None and self._native_args(target) != expected_source):
            return None
        with self._db() as db:
            row = self._ready(db, key, target)
        if not row or not self._same_source(self._source_info(target), row):
            return None
        return self._material(key, row)

    @contextmanager
    def learning_snapshot(self, entry_id, resource_id, item_id, *, expected_kind=None, stop=None):
        key = target_key(ids_of((entry_id, resource_id, item_id)))
        target = self._catalog().get(key)
        if not target or target["format"] not in LEARNING_FORMATS:
            raise DatabaseIndexError("resource_manager.database_source_unavailable")
        if expected_kind is not None and target["format"] != expected_kind:
            raise DatabaseIndexError(SOURCE_CHANGED)
        with self._stage_source(target, stop, purpose="knowledge") as (staged, _):
            yield staged

    def _recovery(self, job):
        return "reconcile_original" if job["job_id"] in self._live_slice_jobs else "fresh_only"

    def _ocr_resume(self, job):
        if job and job["format"] == "pdf" and valid_sha256(job["sha256"]):
            try:
                return DocumentOcr.resume_state(self._material(key_of(job), job))
            except RuntimeError:
                pass  # An unreadable journal is not evidence of a recoverable or retired Task.
        return None, False

    def _pending_ocr(self, job):
        return self._ocr_resume(job)[0]

    def _ocr_runtime(self):
        try:
            current = self.workbench.runtime_instance_ref
            return current if isinstance(current, str) and current else None
        except (RuntimeError, KeyError, AttributeError):
            return None

    def _status(self, job, source_key, complete):
        if job and (job["status"] in ACTIVE or (job["phase"] == "slice" and job["outcome_unknown"]) or
                    (job["source_key"] == source_key and job["status"] in ("failed", "cancelled", "interrupted"))):
            row = {"status": job["status"], "error": job["error"], "done": job["done"], "total": job["total"],
                   "outcome_unknown": bool(job["outcome_unknown"])}
            if job["outcome_unknown"] and job["status"] not in ACTIVE:
                row["recovery"] = self._recovery(job) if job["phase"] == "slice" else "reconcile_original"
            return row
        return {"status": "completed" if complete else "idle", "error": None}

    @staticmethod
    def _base(target):
        return {field: target[field] for field in (*KEYS, "package_name", "item_name", "format", "supported", "reason")}

    def status(self):
        targets = self._catalog()
        settings = load_database_settings(self.path)
        methods = {profile["id"]: profile for profile in settings["methods"]}
        heads, head_errors = {}, {}
        for key, target in targets.items():
            try:
                heads[key] = self._head(target)
            except RuntimeError as error:
                head_errors[key] = getattr(error, "code", None) or "resource_manager.database_publication_unavailable"
                LOG.warning("Unable to read database publication head for %s", key, exc_info=True)
        rows, unresolved = [], []
        ocr_recovery, runtime = {}, cache(self._ocr_runtime)
        with self._db() as db:
            for key, target in targets.items():
                method = self._binding(db, key)
                profile = methods.get(method)
                method = method if profile is not None else None
                first, second = self._job(db, key, "prepare"), self._job(db, key, "slice")
                head = heads.get(key)
                issue = head_errors.get(key) or target["publication_error"]
                summaries, published_at = [], None
                same_method = head is not None and issue is None and head["classification_id"] == method
                current = same_method
                if head is not None:
                    published_at = head["indexed_at_unix_ms"]
                    row = {"method": head["classification_id"], "published_at": published_at}
                    if second and second["publication_ref"] == head["section_sha256"]:
                        saved = json.loads(second["profile_snapshot"])
                        row["method_label"] = saved["label"]
                        if same_method:
                            current = saved == (profile | {"max_slice_chars": effective_max_slice_chars(settings, profile)})
                    summaries.append(row)
                is_published = head is not None or target["database_indexed"]
                slice_status = self._status(second, target["source_key"], is_published and not issue)
                if issue and slice_status["status"] in {"completed", "idle"}:
                    message = ("来源已变更，原有发布已过期。" if issue == SOURCE_CHANGED else
                               "暂时无法核实发布状态，请稍后刷新。" if not is_published else
                               "无法核实原有发布，请检查资源包。")
                    slice_status = {"status": "failed", "error": message}
                prepare = self._status(first, target["source_key"], self._ready(db, key, target) is not None)
                if prepare["status"] in {"interrupted", "failed", "cancelled"} and first["source_key"] == target["source_key"]:
                    original, resumable = self._ocr_resume(first)
                    if (resumable and not prepare["outcome_unknown"] and
                            (target["projection_sha256"] is None or
                             target["projection_sha256"] == first["projection_sha256"])):
                        prepare["ocr_resumable"] = True
                    if original is not None:
                        instance = runtime()
                        fresh = instance is not None and original[1] != instance
                        recovery = "fresh_only" if fresh else "reconcile_original"
                        ocr_recovery[first["job_id"]] = recovery
                        prepare.update(status="interrupted", outcome_unknown=True, recovery=recovery,
                                       error=OCR_FRESH if fresh else OCR_UNKNOWN)
                        if fresh:
                            prepare["job_id"] = first["job_id"]
                rows.append(self._base(target) | {"method": method, "prepare": prepare,
                            "slice": slice_status, "publication_error": issue,
                            "published_at": published_at, "published_methods": summaries,
                            "database_indexed": is_published, "has_current_publication": current})
            for job in db.execute("SELECT * FROM jobs WHERE outcome_unknown=1 ORDER BY queued_at"):
                key = key_of(job)
                target = targets.get(key, {})
                item = ids_of(key) | {"item_name": target.get("item_name", key[2]),
                                  "package_name": target.get("package_name"), "status": job["status"], "error": job["error"],
                                  "job_id": job["job_id"]}
                if job["phase"] == "slice":
                    item["recovery"] = self._recovery(job)
                else:
                    item["phase"] = "prepare"
                    if job["job_id"] in ocr_recovery:
                        item["recovery"] = ocr_recovery[job["job_id"]]
                unresolved.append(item)
            active = db.execute("SELECT 1 FROM jobs WHERE status IN ('queued','running','cancelling') LIMIT 1").fetchone()
        return {"methods": settings["methods"], "items": rows, "active": active is not None,
                "unresolved": unresolved, "publication_scope": "resource_package"}

    def indexed_items(self):
        return [self._base(target) for target in self._catalog().values()
                if (target["database_indexed"] or target["publication_head"] is not None)
                and target["publication_error"] is None]

    def indexed_slices(self, ids=None, *, on_unavailable=None):
        targets = self._catalog()
        for key in dict.fromkeys(ids) if ids is not None else targets:
            target = targets.get(key)
            if target is None or target["publication_error"] is not None:
                metadata, document = {"status": "unavailable"}, None
            else:
                metadata, document = self._read_publication(key, None, None)
            if document is None:
                if on_unavailable:
                    on_unavailable(key, metadata["status"])
                continue
            for row in document["slices"]:
                yield row | ids_of(key) | {"method": metadata["method"], "publication_ref": metadata["publication_ref"]}

    def _read_publication(self, key, method, ref):
        try:
            payload = self.native.call("read_publication", ids_of(key))
            if isinstance(payload, dict) and "readback_ref" in payload:
                sha, section = payload["readback_sha256"], payload["section_sha256"]
                if (not valid_sha256(sha) or not valid_sha256(section)
                        or payload["readback_ref"] != f"readback/{sha}.json"):
                    raise ValueError("invalid publication readback reference")
                if ref is not None and ref != section:
                    return {"status": "publication_changed"}, None
                payload = read_verified_json(self.path / "readback", f"{sha}.json", sha, maximum=_MAX_READBACK_BYTES)
                if payload["section"]["section_sha256"] != section:
                    raise ValueError("publication readback section differs from receipt")
            return project_publication(payload, item_id=key[2], method=method, previous_ref=ref)
        except (RuntimeError, OSError, KeyError, ValueError, TypeError, RecursionError):
            LOG.warning("Unable to project database publication for %s", key, exc_info=True)
            return {"status": "unavailable"}, None

    def bind(self, key, method):
        if method is not None and (not is_profile_key(method) or
                                   not any(row["id"] == method for row in load_database_settings(self.path)["methods"])):
            raise DatabaseIndexError("resource_manager.database_method_invalid")
        target = self._catalog().get(key)
        if not target or not target["supported"]:
            raise DatabaseIndexError("resource_manager.database_source_unavailable")
        with self._gate, self._db(write=True) as db:
            if method is None:
                db.execute("DELETE FROM bindings WHERE entry_id=? AND resource_id=? AND item_id=?", key)
            else:
                db.execute("INSERT INTO bindings VALUES (?,?,?,?) ON CONFLICT DO UPDATE SET method=excluded.method",
                           (*key, method))
        return ids_of(key) | {"method": method}

    def invoke(self, command, args):
        if command == "database_status" and args == {}:
            return self.status()
        if command in ("database_slices", "database_slice_content"):
            return published_view(command, args, self._read_publication)
        if command == "database_slice_image":
            return published_image(args, lambda request: self.native.call("read_publication_image", request))
        if command == "database_bind" and isinstance(args, dict) and args.keys() == {*KEYS, "method"}:
            return self.bind(target_key({k: args[k] for k in KEYS}), args["method"])
        if command in ("database_enqueue", "database_cancel", "database_reconcile") and isinstance(args, dict):
            phase, items = args.get("phase"), args.get("items")
            permitted = {"phase", "items"} | ({"rebuild"} if command == "database_enqueue" and phase == "slice" else set())
            rebuild = args.get("rebuild", False)
            if (args.keys() <= permitted and phase in ("prepare", "slice") and type(rebuild) is bool
                    and isinstance(items, list) and 0 < len(items) <= 1000):
                keys, confirmed, ordinary_items = {}, {}, set()
                for item in items:
                    if (command == "database_enqueue" and phase == "prepare" and isinstance(item, dict)
                            and "original_job_id" in item):
                        original = item["original_job_id"]
                        key = target_key({field: value for field, value in item.items() if field != "original_job_id"})
                        if (not isinstance(original, str) or not _JOB_ID.fullmatch(original)
                                or key in ordinary_items or (key in confirmed and confirmed[key] != original)):
                            raise DatabaseIndexError("resource_manager.invalid_arguments")
                        confirmed[key] = original
                    else:
                        key = target_key(item)
                        if key in confirmed:
                            raise DatabaseIndexError("resource_manager.invalid_arguments")
                        ordinary_items.add(key)
                    keys[key] = None
                if command == "database_enqueue":
                    return self.enqueue(keys, phase, rebuild=rebuild, confirmed=confirmed)
                if command == "database_cancel":
                    return self.cancel(keys, phase)
                if phase == "slice":
                    return self.reconcile(keys)
        raise DatabaseIndexError("resource_manager.invalid_arguments")

    def enqueue(self, keys, phase, *, rebuild=False, confirmed=None):
        targets = self._catalog()
        confirmed = confirmed or {}
        runtime = cache(self._ocr_runtime)
        profiles, heads = {}, {}
        if phase == "slice":
            settings = load_database_settings(self.path)
            profiles = {profile["id"]: profile | {"max_slice_chars": effective_max_slice_chars(settings, profile)}
                        for profile in settings["methods"]}
            if rebuild:
                for key in keys:
                    if key in targets:
                        heads[key] = self._head(targets[key])
        pending, rejected = [], []
        with self._gate, self._db(write=True) as db:
            for key in keys:
                target = targets.get(key)
                prev = self._job(db, key, phase)
                other = self._job(db, key, "prepare" if phase == "slice" else "slice")
                reason, material, profile, head, replacement = None, None, None, heads.get(key), None
                indexed = target and (target["database_indexed"] or target["publication_head"] is not None)
                if self.stop.is_set():
                    reason = "数据库宿主正在关闭"
                elif not target or not target["supported"]:
                    reason = target["reason"] if target else "资源项已不在本机目录"
                elif any(job and (job["status"] in ACTIVE or job["outcome_unknown"] and
                                  job["job_id"] in self._live_slice_jobs) for job in (prev, other)):
                    reason = "该资源项已有正在运行、排队或尚需复核的原任务"
                elif phase == "prepare" and confirmed:
                    if (prev is None or confirmed.get(key) != prev["job_id"] or prev["source_key"] != target["source_key"]
                            or prev["status"] not in {"interrupted", "failed", "cancelled"}
                            or target["format"] != "pdf" or not valid_sha256(prev["projection_sha256"])
                            or (target["projection_sha256"] is not None
                                and prev["projection_sha256"] != target["projection_sha256"])):
                        reason = OCR_CONFIRM
                    else:
                        original = self._pending_ocr(prev)
                        current = runtime() if original is not None else None
                        if current is None or current == original[1]:
                            reason = OCR_CONFIRM
                        else:
                            material, replacement = prev, (original[0], current)
                elif phase == "prepare" and prev and prev["source_key"] == target["source_key"]:
                    original = self._pending_ocr(prev)
                    if original is not None and (current := runtime()) is not None and current != original[1]:
                        reason = OCR_FRESH
                elif phase == "slice":
                    material = self._ready(db, key, target)
                    profile = profiles.get(self._binding(db, key))
                    if target["publication_error"] and head is None:
                        reason = "无法确认已有发布，请先核对资源包。"
                    elif indexed and not rebuild:
                        reason = "已有数据库索引，请使用重建数据库"
                    elif rebuild and head is None:
                        reason = "无法确认要替换的已有数据库索引"
                    elif not material:
                        reason = "请先完成材料整理"
                    elif not profile:
                        reason = "请先选择切片方法"
                if reason:
                    rejected.append(ids_of(key) | {"error": reason})
                    continue
                pending.append((key, uuid4().hex, profile, target, material, head, replacement))
            if phase == "slice" and rejected:
                rejected.extend(ids_of(key) | {"error": "该批次包含未通过门禁的资源项，未排队"}
                                for key, *_ in pending)
                pending.clear()
            db.executemany("""INSERT INTO jobs(job_id,entry_id,resource_id,item_id,phase,method,source_key,format,
                                sha256,stamp,projection_sha256,status,queued_at,profile_snapshot,previous_section)
                               VALUES (?,?,?,?,?,?,?,?,?,?,?,'queued',?,?,?)""", (
                (job_id, *key, phase, profile["id"] if profile else None, target["source_key"], target["format"],
                 material["sha256"] if material else None, material["stamp"] if material else None,
                 material["projection_sha256"] if material else None, time.time_ns(),
                 json.dumps(profile, ensure_ascii=False) if profile else None, head["section_sha256"] if head else None)
                for key, job_id, profile, target, material, head, _ in pending))
            self._confirmed_ocr.update((job_id, replacement) for _, job_id, _, _, _, _, replacement in pending
                                       if replacement is not None)
        if pending:
            self.wake.set()
        return {"accepted": [ids_of(key) for key, *_ in pending], "rejected": rejected}

    def cancel(self, keys, phase):
        accepted, rejected = [], []
        with self._gate, self._db(write=True) as db:
            for key in keys:
                job = self._job(db, key, phase)
                if not job or job["status"] not in ACTIVE:
                    rejected.append(ids_of(key) | {"error": "没有可取消的工作"})
                    continue
                state = "cancelled" if job["status"] == "queued" and not job["outcome_unknown"] else "cancelling"
                if job["status"] == "queued" and job["outcome_unknown"]:
                    # There may already be an accepted Task. Let reconciliation
                    # ask the original owner to cancel it and obtain its report.
                    state = "queued"
                db.execute("UPDATE jobs SET status=?,cancel_requested=1 WHERE job_id=?", (state, job["job_id"]))
                if state == "cancelled":
                    self._confirmed_ocr.pop(job["job_id"], None)
                if self._active and self._active[0] == job["job_id"]:
                    self._active[1].set()
                accepted.append(ids_of(key))
        self.wake.set()
        return {"accepted": accepted, "rejected": rejected}

    def reconcile(self, keys):
        accepted, rejected = [], []
        with self._gate, self._db(write=True) as db:
            for key in keys:
                job = self._job(db, key, "slice")
                if (self.stop.is_set() or not job or not job["outcome_unknown"] or job["status"] in ACTIVE
                        or job["job_id"] not in self._live_slice_jobs):
                    rejected.append(ids_of(key) | {"error": "没有可在原运行中复核的切片任务"})
                    continue
                db.execute("UPDATE jobs SET status='queued',reconcile_only=1,error=NULL WHERE job_id=?", (job["job_id"],))
                accepted.append(ids_of(key))
        if accepted:
            self.wake.set()
        return {"accepted": accepted, "rejected": rejected}

    def _work(self):
        while not self.stop.is_set():
            self.wake.clear()
            cancel = None
            try:
                with self._gate, self._db(write=True) as db:
                    job = db.execute("""SELECT * FROM jobs WHERE status='queued' AND
                                      (phase='prepare' OR reconcile_only=1 OR ?)
                                      ORDER BY reconcile_only DESC,queued_at LIMIT 1""",
                                     (time.monotonic() >= self._slice_ready_at,)).fetchone()
                    if job is not None and not self.stop.is_set():
                        db.execute("UPDATE jobs SET status=? WHERE job_id=?",
                                   ("cancelling" if job["cancel_requested"] else "running", job["job_id"]))
                        cancel = threading.Event()
                        if job["cancel_requested"]:
                            cancel.set()
                        self._active = (job["job_id"], cancel)
            except sqlite3.Error:
                LOG.exception("Database index could not claim queued work")
                self.wake.wait(2)
                continue
            if not job:
                delay = self._slice_ready_at - time.monotonic()
                self.wake.wait(delay if delay > 0 else None)
                continue
            if cancel is None or self.stop.is_set():
                break
            try:
                self._run(job, cancel)
            except Exception as error:
                if not self.stop.is_set():
                    try:
                        self._record_failure(job, error, cancel)
                    except sqlite3.Error:
                        LOG.exception("Database index could not persist failure")
            finally:
                with self._gate:
                    self._active = None

    def _require_running(self, cancel=None):
        if self.stop.is_set():
            raise DatabaseIndexError(INTERRUPTED)
        if cancel is not None and cancel.is_set():
            raise DatabaseIndexError(CANCELLED)

    def _fresh_target(self, job):
        current = self._catalog().get(key_of(job))
        if current and current["supported"] and current["source_key"] == job["source_key"]:
            return current
        return None

    def _run(self, job, cancel):
        self._require_running()
        if not job["reconcile_only"]:
            self._require_running(cancel)
        try:
            target = self._fresh_target(job)
        except RuntimeError:
            if not job["reconcile_only"]:
                raise
            target = None
        if job["phase"] == "prepare" and target:
            self._prepare(job, target, cancel)
        elif job["phase"] == "slice" and (target or job["reconcile_only"]):
            self._slice(job, target, cancel)
        else:
            raise DatabaseIndexError(SOURCE_CHANGED)

    @contextmanager
    def _stage_source(self, target, stop, *, purpose):
        wait = _Stop(self.stop, stop if stop is not None else self.stop)
        stage_id = uuid4().hex
        staged = self._staged / stage_id / ("source." + target["format"])
        identity = {"purpose": purpose, "stage_id": stage_id}
        dispatched = confirmed_done = False
        try:
            self._require_running(stop)
            dispatched = True
            self.native.call("stage_source_begin", identity | {"source": self._native_args(target)})
            while not wait.is_set():
                reply = self.native.call("stage_source_poll", identity)
                state = reply["status"]
                if state == "completed":
                    confirmed_done = True
                    stamp = reply["stamp"]
                    if (not valid_sha256(reply.get("source_sha256")) or not valid_sha256(reply.get("item_projection_sha256"))
                            or not isinstance(stamp, str) or not stamp):
                        raise DatabaseIndexError("resource_manager.database_source_receipt_invalid")
                    file_info = ordinary(staged)
                    if (not stat.S_ISDIR(ordinary(staged.parent).st_mode) or not stat.S_ISREG(file_info.st_mode)
                            or file_info.st_nlink != 1):
                        raise DatabaseIndexError("resource_manager.database_source_receipt_invalid")
                    yield staged, reply
                    return
                elif state != "copying":
                    confirmed_done = True
                    raise DatabaseIndexError(reply.get("error") or "resource_manager.database_source_copy_failed")
                wait.wait(.2)
            self._require_running(stop)
        finally:
            if dispatched and not confirmed_done:
                try:
                    deadline = time.monotonic() + 5
                    while True:
                        response = self.native.call("stage_source_poll", identity | {"cancel": True})
                        if response["status"] in ("completed", "cancelled", "failed"):
                            confirmed_done = True
                            break
                        if response["status"] != "copying" or time.monotonic() >= deadline:
                            break
                        time.sleep(.2)
                except (KeyError, RuntimeError, TypeError, ValueError):
                    LOG.warning("Could not confirm source copy cancellation", exc_info=True)
            if confirmed_done:
                try:
                    if stat.S_ISDIR(ordinary(staged.parent).st_mode):
                        staged.unlink(missing_ok=True)
                        staged.parent.rmdir()
                except (OSError, ValueError):
                    pass

    def _prepare(self, job, target, cancel):
        key = key_of(job)
        with self._gate:
            replacement = self._confirmed_ocr.pop(job["job_id"], None)
        if job["sha256"] is not None and replacement is None:
            raise DatabaseIndexError("resource_manager.database_ocr_original_unconfirmed", OCR_CONFIRM,
                                     outcome_unknown=True)
        with self._stage_source(target, cancel, purpose="database") as (staged, reply):
            sha256, stamp, projection = reply["source_sha256"], reply["stamp"], reply["item_projection_sha256"]
            if replacement is not None and (sha256 != job["sha256"] or not self._same_source(reply, job)):
                raise DatabaseIndexError(SOURCE_CHANGED)
            material = self._generation(key, sha256, target["format"]) / "material"
            if target["format"] == "pdf":
                with self._db(write=True) as db:
                    db.execute("UPDATE jobs SET sha256=?,stamp=?,projection_sha256=? WHERE job_id=?",
                               (sha256, stamp, projection, job["job_id"]))
            ocr = WorkbenchPageOcr(self.workbench, material_root=self.path / "work",
                                   stop_event=self.stop, cancel=cancel, replacement=replacement)

            def progress(done, total):
                self._require_running(cancel)
                with self._db(write=True) as db:
                    db.execute("UPDATE jobs SET done=?,total=? WHERE job_id=?", (done, total, job["job_id"]))
                if target["format"] == "pdf" and done:
                    ocr.committed(material, done)

            with self.material_lock:
                self._require_running(cancel)
                db_materials.prepare(staged, material, source_title=target["item_name"], source_sha256=sha256,
                                     ocr_page=ocr, bind_pdf_ocr=ocr.bind_pdf, on_progress=progress,
                                     check_running=lambda: self._require_running(cancel))
                prepare_visual_renditions(material, lambda: self._require_running(cancel))
            self._assert_current(job, {"stamp": stamp, "projection_sha256": projection})
            with self._gate, self._db(write=True) as db:
                self._require_running(cancel)
                db.execute("""INSERT INTO prepared VALUES(?,?,?,?,?,?,?,?) ON CONFLICT DO UPDATE SET
                              source_key=excluded.source_key,format=excluded.format,sha256=excluded.sha256,
                              stamp=excluded.stamp,projection_sha256=excluded.projection_sha256""",
                           (*key, job["source_key"], job["format"], sha256, stamp, projection))
                self._completed(db, job)

    def _assert_current(self, job, expected):
        target = self._fresh_target(job)
        if target is None or not self._same_source(self._source_info(target), expected):
            raise DatabaseIndexError(SOURCE_CHANGED)
        return target

    def _slice(self, job, target, cancel):
        key = key_of(job)
        material = self._material(key, job)
        have_material = (material / "manifest.json").is_file()
        observe_only = bool(job["reconcile_only"])
        try:
            current = target is not None and self._same_source(self._source_info(target), job)
        except RuntimeError:
            if not observe_only:
                raise
            current = False
        if not current and not observe_only:
            raise DatabaseIndexError(SOURCE_CHANGED)
        if not have_material and not observe_only:
            raise DatabaseIndexError("resource_manager.database_material_unavailable", "标准材料不可用，请重新整理。")
        profile = normalize_database_method(json.loads(job["profile_snapshot"]))
        if profile["id"] != job["method"]:
            raise DatabaseIndexError("resource_manager.database_method_invalid")
        generation = self._generation(key, job["sha256"], job["format"])
        work = generation / "slices" / job["job_id"]
        selected = target if target is not None else ids_of(key) | {"name": key[2]}
        with self._gate:
            self._live_slice_jobs.add(job["job_id"])
        result = self.slicer.slice(selected, job["method"], material if have_material else None, work, profile=profile,
                                   job_ref=index_key_digest(job["job_id"]), reconcile_only=observe_only, cancelled=cancel)
        if observe_only:
            # If publication's ack was lost, only exact readback can settle it.
            metadata, document = self._read_publication(key, job["method"], None)
            if document is not None and document["ingest_id"] == result["external_task_ref"]:
                with self._gate, self._db(write=True) as db:
                    self._completed(db, job, metadata["publication_ref"])
                    self._live_slice_jobs.discard(job["job_id"])
                return
            if (work / "publication-attempt.json").exists():
                raise DatabaseIndexError("resource_manager.database_publication_unconfirmed",
                                         "未确认原发布结果，不会重复写入。", outcome_unknown=True)
        self._require_running(cancel)
        target = self._assert_current(job, job)
        self._publish(job, target, material, work, profile, result, cancel)

    def _publish(self, job, target, material, work, profile, result, cancel):
        ingest = result.get("external_task_ref")
        if not isinstance(ingest, str) or not EXTERNAL.fullmatch(ingest) or result.get("method_profile") != profile:
            raise DatabaseIndexError("resource_manager.database_slice_result_mismatch")
        payload = self.path / "handoff" / (ingest + ".json")
        entries = publication_entries(result, profile)
        atomic_json(payload, {"material_ref": material.relative_to(self.path).as_posix(), "entries": entries})
        with self._gate:
            self._require_running(cancel)
            atomic_json(work / "publication-attempt.json", {"ingest_id": ingest})
            try:
                reply = self.native.call("publish_index", self._native_args(target) | {
                    "stamp": job["stamp"], "source_sha256": job["sha256"], "ingest_id": ingest, "method": job["method"],
                    "item_projection_sha256": job["projection_sha256"],
                    "expected_previous_section_sha256": job["previous_section"],
                    "payload_ref": payload.relative_to(self.path).as_posix(),
                })
                section = reply["section"]
                if (not valid_sha256(section.get("section_sha256")) or section["source"]["source_sha256"] != job["sha256"]
                        or section["source"]["item_id"] != job["item_id"] or section["classification_id"] != job["method"]
                        or section["entry_count"] != len(entries)):
                    raise ValueError("publish response does not attest the requested database")
                with self._db(write=True) as db:
                    self._completed(db, job, section["section_sha256"])
                self._slice_backoff = 2.0
                self._live_slice_jobs.discard(job["job_id"])
            except (RuntimeError, KeyError, ValueError, TypeError, sqlite3.Error) as error:
                code = getattr(error, "code", None)
                if code in {SOURCE_CHANGED, "resource.database_index.formal_item_changed"}:
                    raise DatabaseIndexError(SOURCE_CHANGED) from error
                if code == "resource.database_index.completion_conflict":
                    raise DatabaseIndexError(code, "当前数据库发布已经变化，未替换原有发布。") from error
                # The host may have committed the section already. Only inspect
                # the original authority; never replay an unknown publication.
                raise DatabaseIndexError("resource_manager.database_publication_unconfirmed",
                                         "切片已返回，包内发布状态未确认。", outcome_unknown=True) from error

    @staticmethod
    def _completed(db, job, publication_ref=None):
        db.execute("UPDATE jobs SET status='completed',error=NULL,outcome_unknown=0,publication_ref=? WHERE job_id=?",
                   (publication_ref, job["job_id"]))

    def _record_failure(self, job, error, cancel):
        code = getattr(error, "code", None)
        with self._gate, self._db(write=True) as db:
            self._confirmed_ocr.pop(job["job_id"], None)
            unknown = bool(getattr(error, "outcome_unknown", False))
            terminal = "failed"
            if unknown:
                terminal = "interrupted"
            elif code == SLICE_BUSY and not cancel.is_set():
                self._slice_ready_at = time.monotonic() + self._slice_backoff
                self._slice_backoff = min(self._slice_backoff * 2, 20.)
                terminal = "queued"
            elif cancel.is_set() or code == CANCELLED:
                terminal = "cancelled"
            if not unknown or code in {"resource_manager.database_slice_original_runtime_unavailable",
                                       "llm.workbench.module_task_interrupted_by_restart"}:
                self._live_slice_jobs.discard(job["job_id"])
            detail = _visible_error(error)
            if terminal == "cancelled" and not isinstance(error, OcrDocumentIncomplete):
                detail = "已取消。未替换原有发布。"
            if code == SOURCE_CHANGED and not unknown:
                db.execute("DELETE FROM prepared WHERE entry_id=? AND resource_id=? AND item_id=? AND source_key=?",
                           (*key_of(job), job["source_key"]))
                if job["phase"] == "prepare":
                    db.execute("UPDATE jobs SET sha256=NULL,stamp=NULL,projection_sha256=NULL WHERE job_id=?",
                               (job["job_id"],))
            db.execute("UPDATE jobs SET status=?,error=?,outcome_unknown=? WHERE job_id=?",
                       (terminal, f"{UNKNOWN} {detail}" if unknown and job["phase"] == "slice" else detail,
                        unknown, job["job_id"]))
            if terminal not in ("queued", "cancelled"):
                LOG.warning("Database %s ended %s for %s: %s", job["phase"], terminal, key_of(job), detail)


DBIndex = DatabaseIndex
