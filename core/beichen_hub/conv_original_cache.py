"""Bounded recovery copies; never manages an attachment owner's actual files."""

from contextlib import closing
from hashlib import sha256
import sqlite3
import time


_TTL_SECONDS = 30 * 86400
_MAX_BYTES = 256 * 1024 * 1024
_MAX_LINKS = 4096
_SCHEMA = (
    """CREATE TABLE IF NOT EXISTS original_bytes (
        owner TEXT NOT NULL, workspace TEXT NOT NULL, digest TEXT NOT NULL, data BLOB NOT NULL,
        PRIMARY KEY (owner, workspace, digest)) WITHOUT ROWID""",
    """CREATE TABLE IF NOT EXISTS originals (
        owner TEXT NOT NULL, workspace TEXT NOT NULL, source_id TEXT NOT NULL, attachment_id TEXT NOT NULL,
        native_session TEXT, native_request TEXT, mime_type TEXT NOT NULL, digest TEXT NOT NULL, expires_at INTEGER NOT NULL,
        PRIMARY KEY (owner, workspace, source_id, attachment_id)) WITHOUT ROWID""",
    "CREATE INDEX IF NOT EXISTS originals_expiry ON originals(expires_at)",
    "CREATE INDEX IF NOT EXISTS originals_digest ON originals(owner, workspace, digest)",
)


class ConversationOriginalCache:
    def __init__(self, path):
        self.path = path

    def _connect(self):
        if self.path.is_symlink() or (self.path.exists() and getattr(self.path.lstat(), "st_file_attributes", 0) & 0x400):
            raise OSError("Linked history cache")
        connection = sqlite3.connect(self.path, timeout=2)
        connection.execute("PRAGMA secure_delete=ON")
        return connection

    def read(self, key, *, maximum):
        if not self.path.is_file():
            return None
        with closing(self._connect()) as db:
            return db.execute(
                """SELECT o.mime_type, o.digest, length(b.data),
                          CASE WHEN 0 < length(b.data) AND length(b.data) <= ? THEN b.data END
                   FROM originals o JOIN original_bytes b USING(owner, workspace, digest)
                   WHERE o.owner=? AND o.workspace=? AND o.source_id=? AND o.attachment_id=? AND o.expires_at > ?""",
                (maximum, *key, int(time.time())),
            ).fetchone()

    @staticmethod
    def _drop_orphans(db):
        db.execute("DELETE FROM original_bytes WHERE NOT EXISTS (SELECT 1 FROM originals AS o WHERE "
                   "o.owner=original_bytes.owner AND o.workspace=original_bytes.workspace AND o.digest=original_bytes.digest)")

    @classmethod
    def _expire(cls, db, now):
        db.execute("DELETE FROM originals WHERE expires_at <= ?", (now,))
        cls._drop_orphans(db)

    def prune_expired(self):
        if self.path.is_file():
            with closing(self._connect()) as db, db:
                self._expire(db, int(time.time()))

    def write(self, key, *, native_session, native_request, mime, raw):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        now, digest = int(time.time()), sha256(raw).hexdigest()
        with closing(self._connect()) as db, db:
            # Keep the admission, expiry and quotas atomic across ingress threads.
            db.execute("BEGIN IMMEDIATE")
            for statement in _SCHEMA:
                db.execute(statement)
            self._expire(db, now)
            if db.execute("SELECT 1 FROM originals WHERE owner=? AND workspace=? AND source_id=? AND attachment_id=?", key).fetchone():
                return
            exists = db.execute("SELECT 1 FROM original_bytes WHERE owner=? AND workspace=? AND digest=?", (*key[:2], digest)).fetchone()
            payload_bytes, links = db.execute("SELECT (SELECT COALESCE(SUM(length(data)),0) FROM original_bytes), "
                                              "(SELECT COUNT(*) FROM originals)").fetchone()
            if links >= _MAX_LINKS or payload_bytes + (0 if exists else len(raw)) > _MAX_BYTES:
                # Capacity exhaustion is not permission to evict a still-live original.
                return
            if not exists:
                db.execute("INSERT INTO original_bytes VALUES (?, ?, ?, ?)", (*key[:2], digest, raw))
            db.execute("INSERT INTO originals VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                       (*key, native_session, native_request, mime, digest, now + _TTL_SECONDS))

    def revoke(self, scope, session, *, request=None, key=None, source_id=None):
        if not self.path.is_file():
            return
        with closing(self._connect()) as db, db:
            db.execute("DELETE FROM originals WHERE owner=? AND workspace=? AND native_session=? "
                       "AND (? IS NULL OR native_request=?) AND (? IS NULL OR attachment_id=?) "
                       "AND (? IS NULL OR source_id=?)", (*scope, session, request, request, key, key, source_id, source_id))
            self._drop_orphans(db)
