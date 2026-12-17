"""Exact, per-user/workspace default format with owner-supplied protected storage."""
from __future__ import annotations

from dataclasses import dataclass
from hashlib import sha256
import json
from pathlib import Path
from threading import RLock


def _unique_object(pairs):
    row = dict(pairs)
    if len(row) != len(pairs):
        raise ValueError("note_preference_invalid")
    return row


@dataclass(frozen=True, slots=True)
class NoteDefault:
    format: str = "docx"
    revision: int = 0

    def payload(self):
        return {"format": self.format, "revision": self.revision, "scope": "current_host_user_workspace"}


class NoteFormatPreference:
    def __init__(self, directory: Path, *, read, write):
        self._directory = directory
        self._read, self._write = read, write
        self._lock = RLock()

    def _path(self, scope):
        if len(scope) != 2 or any(type(value) is not str or not 1 <= len(value) <= 256 for value in scope):
            raise ValueError("note_preference_scope_invalid")
        key = sha256(json.dumps(["note-format.v1", *scope], ensure_ascii=True).encode("ascii")).hexdigest()
        return self._directory / f"note-format-{key}.json"

    def _get(self, path):
        try:
            row = json.loads(self._read(path), object_pairs_hook=_unique_object)
        except FileNotFoundError:
            return NoteDefault()
        if (type(row) is not dict or row.keys() != {"format", "revision"} or row["format"] not in ("docx", "ycnote")
                or type(row["revision"]) is not int or not 0 < row["revision"] < 2**31):
            raise ValueError("note_preference_invalid")
        return NoteDefault(row["format"], row["revision"])

    def get(self, scope):
        with self._lock:
            return self._get(self._path(scope))

    def save(self, scope, fmt, revision, *, commit):
        if fmt not in ("docx", "ycnote") or type(revision) is not int or not 0 <= revision < 2**31 - 1:
            raise ValueError("note_preference_invalid")
        with self._lock:
            path = self._path(scope)
            current = self._get(path)
            if current.revision != revision:
                raise ValueError("note_preference_revision_changed")
            if current.format == fmt:
                return current, False
            value = NoteDefault(fmt, revision + 1)
            payload = json.dumps({"format": fmt, "revision": value.revision}).encode("ascii")

            def commit_current():
                if self._get(path) != current:
                    raise ValueError("note_preference_revision_changed")
                commit()

            self._write(path, payload, create=current.revision == 0, commit=commit_current)
            if self._get(path) != value:
                raise OSError("note preference readback mismatch")
            return value, True
