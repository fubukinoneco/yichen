"""Independent read-only decoder for bounded, isolated desktop rehearsal databases."""
from __future__ import annotations

import hashlib
import re

from release_provenance import digest, need
from release_source_inputs import HEX, _decode_json

ERROR = "release.rolling_upgrade_notebook_cold_unproved"
MAX_RESULT = (32 << 20) + 1024
MIN_CHUNK, MAX_CHUNK = 4096, 32768
PACK_THRESHOLD = 2 * MAX_CHUNK
HEADER = b"YNBR\x01"
MAX_ROWS = 8192
KEY = re.compile(r"[a-zA-Z0-9_.:-]{1,160}")
BUSINESS_COLUMNS = {
    "owner": ("singleton", "person", "workspace", "version"),
    "documents": ("id", "title", "kind", "revision", "updated_at", "payload"),
    "operations": ("id", "fingerprint", "result"),
    "templates": ("id", "revision", "payload"),
    "checkpoints": ("draft_id", "instance_id", "document_id", "revision", "base_revision", "generation", "payload",
                    "recovery_intent"),
    "receipt_chunks": ("digest", "bytes"),
}
INTEGER_COLUMNS = {"singleton", "version", "revision", "base_revision", "generation"}
NULLABLE_COLUMNS = {"base_revision", "recovery_intent"}


def _valid_key(value):
    return isinstance(value, str) and KEY.fullmatch(value) and value not in {".", ".."}


def receipt_bytes(db, stored, version):
    if isinstance(stored, str):
        raw = stored.encode("utf-8")
        need(0 < len(raw) <= MAX_RESULT, ERROR)
        return raw
    need(version == 3 and isinstance(stored, bytes) and stored.startswith(HEADER) and len(stored) >= 73, ERROR)
    length = int.from_bytes(stored[5:9], "little")
    keys = memoryview(stored)[41:]
    count = len(keys) // 32
    need(0 < length <= MAX_RESULT and len(keys) % 32 == 0
         and (length - 1) // MAX_CHUNK < count <= (length - 1) // MIN_CHUNK + 1, ERROR)
    result = bytearray()
    for index in range(count):
        key = bytes(keys[index * 32:index * 32 + 32])
        rows = db.execute("SELECT bytes FROM receipt_chunks WHERE digest=? LIMIT 2", (key,)).fetchall()
        need(len(rows) == 1, ERROR)
        row = rows[0]
        minimum = 1 if index == count - 1 else MIN_CHUNK
        need(isinstance(row[0], bytes) and minimum <= len(row[0]) <= MAX_CHUNK
             and len(row[0]) <= length - len(result) and hashlib.sha256(row[0]).digest() == key, ERROR)
        result.extend(row[0])
    need(len(result) == length and hashlib.sha256(result).digest() == stored[9:41], ERROR)
    result.decode("utf-8", errors="strict")
    return bytes(result)


class NotebookReader:
    """Do not interpret an unreadable packed receipt as evidence that a note is new."""

    def __init__(self, db, spec):
        self.db = db
        tables = {name: (kind, count, without_rowid) for _, name, kind, count, without_rowid, _ in
                  db.execute("PRAGMA main.table_list") if not name.startswith("sqlite_")}
        need(tables.get("owner") == ("table", 4, 0), ERROR)
        owners = db.execute("SELECT rowid,singleton,person,workspace,version FROM owner LIMIT 2").fetchall()
        need(len(owners) == 1 and owners[0][:4] == (1, 1, spec["person"], spec["workspace"])
             and type(owners[0][4]) is int and owners[0][4] in (1, 2, 3), ERROR)
        self.owner = owners[0][:-1]
        self.version = owners[0][4]
        self.tables, self.columns = self._schema(tables)
        self.documents, self.operations = (self.tables[role] for role in ("documents", "operations"))
        self.history = {}
        self.operation_rows = {}
        self.receipt_encoding = {}
        self.revisions = {}
        self.document_ids = set()
        self.packed_operations = set()
        # A small test database can encode a very large logical history. Reject an
        # oversized QA specimen rather than silently sampling it or expanding forever.
        remaining = 128 << 20
        for rowid, op, fingerprint, stored in db.execute(f"SELECT rowid,id,fingerprint,result FROM {self.operations}"):
            need(_valid_key(op) and op not in self.history and len(self.history) < MAX_ROWS
                 and isinstance(fingerprint, str) and HEX.fullmatch(fingerprint), ERROR)
            raw = receipt_bytes(db, stored, self.version)
            remaining -= len(raw)
            need(remaining >= 0, ERROR)
            result = _decode_json(raw)
            need(isinstance(result, dict), ERROR)
            self.history[op] = (fingerprint, hashlib.sha256(raw).hexdigest())
            self.operation_rows[op] = (rowid, self.history[op])
            if self.version == 3:
                self.receipt_encoding[op] = hashlib.sha256(stored).hexdigest() if isinstance(stored, bytes) else None
            if "document" not in result:
                # Only the two template results have no document. A detached
                # receipt cannot establish that a document ID has never existed.
                need(isinstance(result.get("id"), str) and (
                    (set(result) == {"id", "deleted"} and result["deleted"] is True)
                    or (set(result) == {"id", "revision", "template"} and type(result["revision"]) is int
                        and result["revision"] > 0)), ERROR)
                continue
            receipt = result["receipt"]
            doc_id, revision = receipt["document_id"], receipt["revision"]
            need(receipt["operation_id"] == op and isinstance(doc_id, str) and type(revision) is int
                 and revision > 0 and result["document"]["id"] == doc_id
                 and type(result["document"]["revision"]) is int and result["document"]["revision"] == revision
                 and isinstance(receipt["updated_at"], str) and result["document"]["updatedAt"] == receipt["updated_at"], ERROR)
            if isinstance(stored, bytes):
                need(len(raw) >= PACK_THRESHOLD, ERROR)
                self.packed_operations.add(op)
            self.document_ids.add(doc_id)
            self.revisions.setdefault((doc_id, revision), []).append(op)
        self.history_sha256 = digest(self.history)

    def _schema(self, tables):
        columns = dict(BUSINESS_COLUMNS)
        if self.version != 3:
            del columns["receipt_chunks"]
        if self.version == 1:
            columns["checkpoints"] = columns["checkpoints"][:-1]
        names = {role: f"{role}_v3" if self.version == 3 and role not in {"owner", "receipt_chunks"} else role
                 for role in columns}
        need(tables == {name: ("table", len(columns[role]), int(role == "receipt_chunks"))
                        for role, name in names.items()}, ERROR)
        for role, name in names.items():
            shape = [(col, decl.upper(), pk, hidden) for _, col, decl, _, _, pk, hidden in
                     self.db.execute(f"PRAGMA main.table_xinfo({name})")]
            need(shape == [(col, "BLOB" if role == "receipt_chunks" else "INTEGER" if col in INTEGER_COLUMNS else "TEXT",
                            int(index == 0), 0) for index, col in enumerate(columns[role])], ERROR)
        return names, columns

    def _rows(self, role):
        projection = ",".join(self.columns[role])
        if role == "checkpoints" and self.version == 1:
            # The production migration appends a nullable column without populating it.
            projection += ",NULL"
        rows = {}
        for rowid, key, *values in self.db.execute(f"SELECT rowid,{projection} FROM {self.tables[role]}"):
            need(_valid_key(key) and key not in rows and len(rows) < MAX_ROWS, ERROR)
            cells = []
            for col, value in zip(BUSINESS_COLUMNS[role][1:], values, strict=True):
                if value is None and col in NULLABLE_COLUMNS:
                    cells.append(None)
                elif col in INTEGER_COLUMNS:
                    need(type(value) is int, ERROR)
                    cells.append(value)
                else:
                    need(isinstance(value, str), ERROR)
                    cells.append(hashlib.sha256(value.encode("utf-8")).hexdigest())
            rows[key] = digest((rowid, cells))
        return rows

    def snapshot(self):
        """Retain only row digests, including exact text, metadata, and row identity."""
        need(self.db.execute("PRAGMA main.integrity_check(1)").fetchone() == ("ok",), ERROR)
        chunks = {}
        if self.version == 3:
            for key, payload in self.db.execute("SELECT digest,bytes FROM receipt_chunks"):
                need(isinstance(key, bytes) and len(key) == 32 and key.hex() not in chunks and len(chunks) < MAX_ROWS
                     and isinstance(payload, bytes) and 1 <= len(payload) <= MAX_CHUNK
                     and hashlib.sha256(payload).digest() == key, ERROR)
                chunks[key.hex()] = len(payload)
        return {
            "settings": {name: self.db.execute(f"PRAGMA main.{name}").fetchone()[0]
                         for name in ("user_version", "application_id")},
            "rows": {"owner": {"1": digest(self.owner)}, **{role: self._rows(role) for role in
                     ("documents", "templates", "checkpoints")}, "operations": self.operation_rows, "receipt_chunks": chunks},
            "receipt_encoding": self.receipt_encoding,
        }

    def revision_op(self, doc_id, revision):
        keys = self.revisions.get((doc_id, revision), [])
        need(len(keys) == 1, ERROR)
        return keys[0]

    def operation(self, op):
        row = self.db.execute(f"SELECT result FROM {self.operations} WHERE id=?", (op,)).fetchone()
        need(row is not None and op in self.history, ERROR)
        raw = receipt_bytes(self.db, row[0], self.version)
        fingerprint, expected = self.history[op]
        need(hashlib.sha256(raw).hexdigest() == expected, ERROR)
        return fingerprint, _decode_json(raw)
