"""Private design document pages and exact mutation receipts in one transaction."""

from __future__ import annotations

import os
import sqlite3
from contextlib import closing, contextmanager, nullcontext
from pathlib import Path
from urllib.parse import quote

from core.yichen_llm_workbench.v2.conversations.history import _regular
from core.yichen_llm_workbench.v2.store.store import (
    _PinnedDirectoryAuthority,
    _PinnedRegularFileAuthority,
)

from .contracts import FrameworkError
from .storage import STORAGE_FAILURES


_APPLICATION_ID = 0x59434444
_VERSION = 1
_SCHEMA = """
CREATE TABLE design_windows(
    session_key TEXT PRIMARY KEY NOT NULL,
    owner_key TEXT NOT NULL,
    active_file_id TEXT NOT NULL,
    selection_ref TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE INDEX design_windows_owner ON design_windows(owner_key);
CREATE TABLE design_files(
    session_key TEXT NOT NULL REFERENCES design_windows(session_key) ON DELETE CASCADE,
    file_id TEXT NOT NULL,
    title TEXT NOT NULL,
    format TEXT NOT NULL CHECK(format IN ('chat', 'docx', 'pptx')),
    revision INTEGER NOT NULL CHECK(revision >= 1),
    page_count INTEGER NOT NULL CHECK(page_count >= 1),
    updated_at_ms INTEGER NOT NULL,
    build_selection_ref TEXT NOT NULL,
    PRIMARY KEY(session_key, file_id)
) WITHOUT ROWID;
CREATE TABLE design_pages(
    session_key TEXT NOT NULL,
    file_id TEXT NOT NULL,
    number INTEGER NOT NULL CHECK(number != 0),
    title TEXT NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(session_key, file_id, number),
    FOREIGN KEY(session_key, file_id) REFERENCES design_files(session_key, file_id) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE TABLE design_receipts(
    session_key TEXT NOT NULL REFERENCES design_windows(session_key) ON DELETE CASCADE,
    operation_id TEXT NOT NULL,
    request_sha256 TEXT NOT NULL,
    result_json TEXT NOT NULL,
    PRIMARY KEY(session_key, operation_id)
) WITHOUT ROWID;
"""


class DesignDocumentStore:
    def __init__(self, root: Path) -> None:
        self.root = root / "design_documents"
        self.path = self.root / "documents-v1.sqlite3"

    def _check_companions(self) -> bool:
        # No WAL database or replacement journal can be used as an alternate input.
        for suffix in ("-wal", "-shm"):
            try:
                self.path.with_name(self.path.name + suffix).lstat()
            except FileNotFoundError:
                continue
            raise FrameworkError("design_storage_unavailable")
        try:
            _regular(self.path.with_name(self.path.name + "-journal"))
        except FileNotFoundError:
            return False
        return True

    def _identity(self) -> tuple[int, int]:
        info = _regular(self.path)
        return info.st_dev, info.st_ino

    def _sqlite_uri(self) -> str:
        native_path = str(self.path)
        if os.name == "nt" and native_path.startswith("\\\\?\\"):
            # Encode the exact pinned path without treating the Win32 prefix as a URI authority.
            return f"file:{quote(native_path, safe='')}?mode=rw"
        return self.path.as_uri() + "?mode=rw"

    @staticmethod
    def _prepare(db: sqlite3.Connection, *, create: bool) -> bool:
        db.execute("PRAGMA foreign_keys=ON")
        db.execute("PRAGMA trusted_schema=OFF")
        db.execute("PRAGMA temp_store=MEMORY")
        if db.execute("PRAGMA journal_mode").fetchone()[0] != "delete":
            raise FrameworkError("design_storage_unavailable")
        db.execute("PRAGMA synchronous=FULL")
        db.execute("PRAGMA secure_delete=ON")
        application = db.execute("PRAGMA application_id").fetchone()[0]
        version = db.execute("PRAGMA user_version").fetchone()[0]
        if (application, version) == (_APPLICATION_ID, _VERSION):
            return True
        if application or version or db.execute("SELECT 1 FROM sqlite_master LIMIT 1").fetchone() is not None:
            raise FrameworkError("design_storage_unavailable")
        if not create:
            return False
        db.executescript(
            "BEGIN IMMEDIATE;" + _SCHEMA
            + f"PRAGMA application_id={_APPLICATION_ID};PRAGMA user_version={_VERSION};COMMIT;"
        )
        return True

    @contextmanager
    def transaction(self, *, write: bool = False, create: bool = False):
        """The conversation owner's catalog lock serializes callers, including close."""
        commit_attempted = False
        try:
            if not create:
                try:
                    _regular(self.root, directory=True)
                except FileNotFoundError:
                    yield None
                    return
            with _PinnedDirectoryAuthority((self.root,), create=create) as authority:
                has_journal = self._check_companions()
                try:
                    identity = self._identity()
                except FileNotFoundError:
                    if has_journal:
                        raise FrameworkError("design_storage_unavailable") from None
                    if not create:
                        yield None
                        return
                    with self.path.open("xb"):
                        pass
                    identity = self._identity()
                # The Windows pin shares read/write with SQLite and denies replacement.
                pin = (_PinnedRegularFileAuthority(self.path, parent_authority=authority)
                       if os.name == "nt" else nullcontext())
                with pin, closing(sqlite3.connect(self._sqlite_uri(), uri=True, timeout=1.0)) as db:
                    if self._identity() != identity:
                        raise FrameworkError("design_storage_unavailable")
                    if not self._prepare(db, create=create):
                        yield None
                        return
                    db.row_factory = sqlite3.Row
                    if write:
                        db.execute("BEGIN IMMEDIATE")
                    else:
                        db.execute("PRAGMA query_only=ON")
                    yield db
                    authority.verify_live_epoch_hold()
                    if self._identity() != identity:
                        raise FrameworkError("design_storage_unavailable")
                    if write:
                        commit_attempted = True
                        db.commit()
        except (sqlite3.Error, *STORAGE_FAILURES) as error:
            code = "design_result_unknown" if commit_attempted else "design_storage_unavailable"
            raise FrameworkError(code) from error
