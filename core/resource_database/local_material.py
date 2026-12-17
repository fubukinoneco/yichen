"""The host-only knowledge source reader shares prepared resource material."""

from collections import OrderedDict
from html.parser import HTMLParser
import logging
from pathlib import Path, PurePosixPath
import re
import sqlite3
from threading import Condition, Event, Lock, Thread
from uuid import uuid4
from xml.etree import ElementTree
from zipfile import ZipFile

from . import db_materials
from .db_material_convert import converted_source
from .db_material_text import decode_material_text
from .index import INTERRUPTED, LEARNING_FORMATS, SOURCE_CHANGED, index_key_digest
from .publication import KEYS, DatabaseIndexError, target_key, valid_sha256
from .storage import atomic_bytes, ordinary


_WINDOW_BYTES = 8192
_MAX_TEXT_BYTES = 32 * 1024 * 1024
_MAX_PENDING = 16
_REF = re.compile(r"[0-9a-f]{32}\Z")
_RUN_REF = re.compile(r"run_[0-9a-f]{32}\Z")
_CODE = re.compile(r"(?:knowledge|resource_manager)\.[a-z0-9_.]{1,101}\Z")
_LOG = logging.getLogger(__name__)
_INVALID = "resource_manager.invalid_arguments"
_UNAVAILABLE = "knowledge.local_material_unavailable"
_PREPARE_REQUIRED = "knowledge.local_material_prepare_required"
_REF_UNKNOWN = "knowledge.local_material_preparation_unknown"
_SCAN_REQUIRES_OCR = "knowledge.local_material_requires_ocr"


class _HtmlText(HTMLParser):
    _hidden = {"head", "script", "style", "noscript", "template", "nav", "footer", "svg", "iframe"}
    _blocks = {"p", "br", "article", "section", "div", "main", "h1", "h2", "h3", "h4", "h5", "h6",
               "li", "blockquote", "tr", "pre"}

    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.parts, self.hidden = [], []

    def handle_starttag(self, tag, attrs):
        if tag in self._hidden:
            self.hidden.append(tag)
        if not self.hidden and tag in self._blocks:
            self.parts.append("\n")

    def handle_endtag(self, tag):
        if self.hidden and tag == self.hidden[-1]:
            self.hidden.pop()
        if not self.hidden and tag in self._blocks:
            self.parts.append("\n")

    def handle_data(self, data):
        if not self.hidden:
            self.parts.append(data)


def _extra_learning_text(staged, kind):
    def bounded(stream):
        data = stream.read(_MAX_TEXT_BYTES + 1)
        if len(data) > _MAX_TEXT_BYTES:
            raise DatabaseIndexError("resource_manager.database_material_too_large")
        return data

    if kind == "odt":
        with ZipFile(staged) as archive, archive.open("content.xml") as doc:
            root = ElementTree.fromstring(bounded(doc))
        text_ns = "{urn:oasis:names:tc:opendocument:xmlns:text:1.0}"
        return "\n\n".join("".join(node.itertext()) for node in root.iter()
                           if node.tag in {text_ns + "p", text_ns + "h"})
    with staged.open("rb") as doc:
        text = decode_material_text(bounded(doc), allow_gb18030=True)
    if kind not in {"html", "htm"}:
        return text
    parser = _HtmlText()
    parser.feed(text)
    parser.close()
    return "\n\n".join(line for line in (" ".join(part.split()) for part in "".join(parser.parts).splitlines()) if line)


class KnowledgeMaterialReader:
    def __init__(self, index):
        self._index = index
        self._condition = Condition()
        self._closed = Event()
        self._pending = OrderedDict()
        self._scheduled = set()
        self._worker = None
        self._cursor_lock = Lock()
        self._cursors = OrderedDict()

    def _snapshot(self, expected):
        if (not isinstance(expected, dict) or expected.keys() != {*KEYS, "credential_revision", "relative_ref"}
                or type(expected["credential_revision"]) is not int or not 0 < expected["credential_revision"] < 1 << 53
                or not isinstance(expected["relative_ref"], str) or not 0 < len(expected["relative_ref"]) <= 4096):
            raise DatabaseIndexError(_INVALID)
        key = target_key({field: expected[field] for field in KEYS})
        name = PurePosixPath(expected["relative_ref"]).name
        kind = PurePosixPath(name).suffix.lower()[1:]
        if kind not in LEARNING_FORMATS:
            raise DatabaseIndexError(SOURCE_CHANGED)
        info = self._index._source_info(expected)
        snapshot = index_key_digest([*key, expected["credential_revision"], expected["relative_ref"],
                          info["stamp"], info["item_projection_sha256"]])
        return snapshot, expected | {"format": kind, "item_name": name}, key, info

    def _standard_digest(self, db, key, kind, info):
        index = self._index
        row = db.execute("""SELECT * FROM prepared WHERE entry_id=? AND resource_id=? AND item_id=?""", key).fetchone()
        if (row and row["format"] == kind and valid_sha256(row["sha256"]) and index._same_source(info, row)
                and index._readable_material(key, row)):
            return row["sha256"]
        return None

    def _prepared_path(self, key, kind, digest):
        if not valid_sha256(digest):
            raise DatabaseIndexError(_UNAVAILABLE)
        index = self._index
        if "." + kind in db_materials.SUPPORTED_EXTENSIONS:
            material = index._generation(key, digest, kind) / "material"
        else:
            material = index.path / "learning-material" / digest / kind / index_key_digest(key)
            if kind == "rtf":
                material /= "reading"
        return material / db_materials.READING_FILENAME

    @staticmethod
    def _failed(code, ref=None):
        return {"status": "failed", "preparation_ref": ref, "code": code}

    @staticmethod
    def _ready(ref=None):
        return {"status": "ready", "preparation_ref": ref}

    def _progress(self, row):
        ref = row["preparation_ref"]
        status = row["status"]
        if status == "failed":
            return self._failed(row["code"], ref)
        if status == "ready":
            return self._ready(ref)
        return {"status": "preparing", "preparation_ref": ref,
                "stage": row["stage"] if ref in self._scheduled else "interrupted",
                "done": row["done"], "total": row["total"]}

    def prepare(self, args):
        if (not isinstance(args, dict) or args.keys() != {"target", "run_ref"}
                or not isinstance(args["run_ref"], str) or not _RUN_REF.fullmatch(args["run_ref"])):
            raise DatabaseIndexError(_INVALID)
        snapshot, target, key, info = self._snapshot(args["target"])
        run_key = (args["run_ref"], index_key_digest(key))
        index = self._index
        with self._condition:
            self._require_running()
            with index._db(write=True) as db:
                row = db.execute("""SELECT p.* FROM knowledge_preparation_runs AS r
                                    JOIN knowledge_preparations AS p USING (preparation_ref)
                                    WHERE r.run_ref=? AND r.target_key=?""", run_key).fetchone()
                if row is not None:
                    if row["snapshot_key"] != snapshot:
                        return self._failed(SOURCE_CHANGED, row["preparation_ref"])
                else:
                    row = db.execute("""SELECT * FROM knowledge_preparations WHERE snapshot_key=? AND status!='failed'
                                        ORDER BY rowid DESC LIMIT 1""", (snapshot,)).fetchone()
                    if (row is not None and row["status"] == "ready"
                            and not self._prepared_path(key, target["format"], row["sha256"]).is_file()):
                        row = None
                    digest = self._standard_digest(db, key, target["format"], info)
                    if row is None or digest is not None and row["status"] != "ready":
                        if digest is None and len(self._scheduled) >= _MAX_PENDING:
                            return self._failed("knowledge.local_material_preparation_queue_full")
                        ref = uuid4().hex
                        db.execute("""INSERT INTO knowledge_preparations (preparation_ref,snapshot_key,status,stage,sha256)
                                      VALUES (?,?,?,?,?)""",
                                   (ref, snapshot, "ready" if digest else "preparing", None if digest else "queued", digest))
                        row = db.execute("SELECT * FROM knowledge_preparations WHERE preparation_ref=?", (ref,)).fetchone()
                    db.execute("INSERT INTO knowledge_preparation_runs VALUES (?,?,?)", (*run_key, row["preparation_ref"]))
                ref = row["preparation_ref"]
                schedule = row["status"] == "preparing" and ref not in self._scheduled
                if schedule:
                    if len(self._scheduled) >= _MAX_PENDING:
                        return self._failed("knowledge.local_material_preparation_queue_full", ref)
                    db.execute("UPDATE knowledge_preparations SET stage='queued' WHERE preparation_ref=?", (ref,))
                    row = db.execute("SELECT * FROM knowledge_preparations WHERE preparation_ref=?", (ref,)).fetchone()
            if schedule:
                # A runnable job is visible only after its owner-frozen ledger commit.
                self._scheduled.add(ref)
                self._pending[ref] = (target, key, info)
                if self._worker is None or not self._worker.is_alive():
                    self._worker = Thread(target=self._background, name="resource-knowledge-material", daemon=True)
                    self._worker.start()
                self._condition.notify()
            return self._progress(row)

    def read(self, args):
        if (not isinstance(args, dict) or not {"target", "offset"} <= args.keys() <= {"target", "offset", "preparation_ref"}
                or type(args["offset"]) is not int or not 0 <= args["offset"] < 1 << 32):
            raise DatabaseIndexError(_INVALID)
        ref = args.get("preparation_ref")
        if ref is not None and (not isinstance(ref, str) or not _REF.fullmatch(ref)):
            raise DatabaseIndexError(_INVALID)
        snapshot, target, key, info = self._snapshot(args["target"])
        with self._condition, self._index._db() as db:
            if ref is None:
                digest = self._standard_digest(db, key, target["format"], info)
                # A passive probe can see the first already-prepared page only.
                # Subsequent pages must carry an explicit frozen source receipt.
                if digest is None or args["offset"] != 0:
                    return self._failed(_PREPARE_REQUIRED)
            else:
                row = db.execute("SELECT * FROM knowledge_preparations WHERE preparation_ref=?", (ref,)).fetchone()
                if row is None:
                    return self._failed(_REF_UNKNOWN, ref)
                if row["snapshot_key"] != snapshot:
                    same_item = db.execute("""SELECT 1 FROM knowledge_preparation_runs
                                             WHERE preparation_ref=? AND target_key=? LIMIT 1""",
                                           (ref, index_key_digest(key))).fetchone()
                    return self._failed(SOURCE_CHANGED if same_item else _REF_UNKNOWN, ref)
                if row["status"] != "ready":
                    return self._progress(row)
                digest = row["sha256"]
        try:
            path = self._prepared_path(key, target["format"], digest)
            return self._ready(ref) | self._read_window(path, args["offset"])
        except DatabaseIndexError as error:
            return self._failed(error.code, ref)
        except (FileNotFoundError, UnicodeError, ValueError) as error:
            _LOG.warning("Prepared knowledge material is unavailable: %s", type(error).__name__)
            return self._failed(_UNAVAILABLE, ref)

    def _require_running(self):
        if self._closed.is_set():
            raise DatabaseIndexError(INTERRUPTED)
        self._index._require_running()

    def close(self):
        self._closed.set()
        with self._condition:
            self._condition.notify()

    def _record(self, ref, status, *, stage=None, done=None, total=None, digest=None, code=None):
        with self._index._db(write=True) as db:
            db.execute("""UPDATE knowledge_preparations SET status=?,stage=?,done=?,total=?,sha256=?,code=?
                          WHERE preparation_ref=?""", (status, stage, done, total, digest, code, ref))

    def _background(self):
        while True:
            with self._condition:
                self._condition.wait_for(lambda: self._closed.is_set() or bool(self._pending))
                if self._closed.is_set():
                    return
                ref, (target, key, info) = self._pending.popitem(last=False)
            try:
                digest = self._prepare_owned(ref, target, key, info)
                self._require_running()
                self._record(ref, "ready", digest=digest)
            except Exception as error:
                code = getattr(error, "code", None)
                if code == "database_ocr_unavailable":
                    code = _SCAN_REQUIRES_OCR
                elif isinstance(code, str) and "." not in code:
                    code = f"resource_manager.{code}"
                if not isinstance(code, str) or not _CODE.fullmatch(code):
                    code = "knowledge.local_material_prepare_failed"
                    _LOG.warning("Knowledge preparation failed: %s", type(error).__name__)
                if not self._closed.is_set() and not self._index.stop.is_set():
                    try:
                        self._record(ref, "failed", code=code)
                    except sqlite3.Error:
                        _LOG.exception("Knowledge preparation failure could not be recorded")
            finally:
                with self._condition:
                    self._scheduled.discard(ref)

    def _prepare_owned(self, ref, target, key, info):
        index, kind = self._index, target["format"]
        def progress(done, total):
            self._require_running()
            self._record(ref, "preparing", stage="preparing_text", done=done, total=total)

        with index.material_lock:
            self._require_running()
            if index._source_info(target) != info:
                raise DatabaseIndexError(SOURCE_CHANGED)
            with index._db() as db:
                if digest := self._standard_digest(db, key, kind, info):
                    return digest
            self._record(ref, "preparing", stage="staging")
            with index._stage_source(target, self._closed, purpose="knowledge") as (staged, receipt):
                digest = receipt["source_sha256"]
                if any(receipt[field] != info[field] for field in ("stamp", "item_projection_sha256")):
                    raise DatabaseIndexError(SOURCE_CHANGED)
                self._record(ref, "preparing", stage="converting")
                path = self._prepared_path(key, kind, digest)
                if "." + kind in db_materials.SUPPORTED_EXTENSIONS:
                    db_materials.prepare(staged, path.parent, source_sha256=digest, source_title=target["item_name"],
                                         on_progress=progress, check_running=self._require_running)
                elif not path.is_file():
                    path.parent.mkdir(parents=True, exist_ok=True)
                    if kind == "rtf":
                        converted = converted_source(staged, path.parent.parent, check_running=self._require_running)
                        db_materials.prepare(converted, path.parent, source_title=target["item_name"], source_sha256=digest,
                                             on_progress=progress, check_running=self._require_running)
                    else:
                        text = _extra_learning_text(staged, kind)
                        if not text.strip():
                            raise DatabaseIndexError("knowledge.material_has_no_readable_content")
                        self._require_running()
                        atomic_bytes(path, text.encode("utf-8"))
                self._require_running()
                if not path.is_file() or index._source_info(target) != info:
                    raise DatabaseIndexError(SOURCE_CHANGED)
                return digest

    def _read_window(self, path: Path, offset: int):
        from stat import S_ISDIR, S_ISREG

        root = self._index.path
        relative = path.relative_to(root)
        for parent in reversed(relative.parents):
            if not S_ISDIR(ordinary(root / parent).st_mode):
                raise DatabaseIndexError("resource_manager.database_material_unavailable")
        info = ordinary(path)
        if not S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise DatabaseIndexError("resource_manager.database_material_unavailable")
        identity = (path, info.st_dev, info.st_ino, info.st_mtime_ns, info.st_size)
        with self._cursor_lock:
            cookie = self._cursors.get(identity, {}).get(offset)
        with path.open(encoding="utf-8", newline="") as document:
            if cookie is not None:
                document.seek(cookie)
            else:
                remaining = offset
                while remaining:
                    count = len(document.read(min(remaining, 32768)))
                    if not count:
                        raise DatabaseIndexError("knowledge.source_offset_invalid")
                    remaining -= count
            start = document.tell()
            raw = document.read(_WINDOW_BYTES + 1).encode("utf-8")
            text = raw[:_WINDOW_BYTES].decode("utf-8", errors="ignore")
            following = offset + len(text) if len(raw) > _WINDOW_BYTES else None
            if following is not None:
                document.seek(start)
                document.read(len(text))
                with self._cursor_lock:
                    cursors = self._cursors.setdefault(identity, OrderedDict())
                    cursors[following] = document.tell()
                    self._cursors.move_to_end(identity)
                    if len(cursors) > 64:
                        cursors.popitem(last=False)
                    if len(self._cursors) > 16:
                        self._cursors.popitem(last=False)
        return {"text": text, "next_offset": following}
