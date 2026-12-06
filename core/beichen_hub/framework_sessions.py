"""Independent trusted-device sessions in the framework history owner."""

import json
import re
import secrets
import time
from contextlib import closing

from .conversation_history import HISTORY_PAGE_SIZE, _NATIVE_TITLE_TRIM


OPERATIONS = frozenset(f"framework.session.{op}" for op in ("list", "create", "rename", "close"))
_HEX_32 = re.compile(r"[0-9a-f]{32}")
_HEX_64 = re.compile(r"[0-9a-f]{64}")


def _hex(value, pattern):
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def _summary(row):
    opened = row["state"] == "open"
    return {
        "session": {"authority": "framework", "source_workspace_id": row["workspace_id"],
                    "conversation_id": row["conversation_id"]},
        "target": {"kind": "beichen"}, "title": row["title"], "state": row["state"],
        "revision": row["revision"], "created_at_unix_ms": row["created_at_unix_ms"],
        "updated_at_unix_ms": row["updated_at_unix_ms"],
        "capabilities": {"send": opened, "rename": opened, "close": opened},
    }


class FrameworkSessions:
    def __init__(self, history):
        self._history = history
        with closing(history._connect()) as connection:
            connection.executescript("""
                CREATE TABLE IF NOT EXISTS framework_personal_sessions (
                    workspace_id TEXT NOT NULL, account_id TEXT NOT NULL,
                    conversation_id TEXT NOT NULL, title TEXT NOT NULL,
                    state TEXT NOT NULL CHECK(state IN ('open','closed')),
                    revision INTEGER NOT NULL, created_at_unix_ms INTEGER NOT NULL,
                    updated_at_unix_ms INTEGER NOT NULL,
                    PRIMARY KEY(workspace_id, conversation_id)
                );
                CREATE INDEX IF NOT EXISTS idx_framework_personal_sessions_directory
                ON framework_personal_sessions(workspace_id, account_id, state,
                                              created_at_unix_ms DESC, conversation_id DESC);
                CREATE TABLE IF NOT EXISTS framework_personal_session_receipts (
                    workspace_id TEXT NOT NULL, account_id TEXT NOT NULL,
                    mutation_id TEXT NOT NULL, canonical_request TEXT NOT NULL, receipt TEXT NOT NULL,
                    PRIMARY KEY(workspace_id, account_id, mutation_id)
                );
            """)

    def handle(self, operation, payload):
        if not isinstance(payload, dict) or payload.keys() != {"workspace_id", "account_id", "request"}:
            raise ValueError("framework.session_invalid")
        scope = (payload["workspace_id"], payload["account_id"])
        if not _hex(scope[0], _HEX_32) or not _hex(scope[1], _HEX_64):
            raise ValueError("framework.session_denied")
        request = payload["request"]
        if not isinstance(request, dict):
            raise ValueError("framework.session_invalid")
        if operation == "framework.session.list":
            return self._list(scope, request)
        return self._mutate(scope, operation.removeprefix("framework.session."), request)

    def require(self, workspace, account, conversation, *, opened=False):
        if not _hex(workspace, _HEX_32) or not _hex(account, _HEX_64) or not _hex(conversation, _HEX_32):
            raise ValueError("framework.session_invalid")
        with closing(self._history._connect()) as connection:
            return self._require(connection, (workspace, account), conversation, opened=opened)

    def visible_messages(self, workspace, account, conversation, message_ids):
        if not message_ids:
            return []
        if len(message_ids) > 1024:
            raise ValueError("framework.request_invalid")
        marks = ",".join("?" for _ in message_ids)
        with closing(self._history._connect()) as connection:
            return [row[0] for row in connection.execute(
                f"""SELECT message_id FROM conversation_messages
                    WHERE workspace_id=? AND actor_id=? AND session_id=? AND message_id IN ({marks})""",
                (workspace, account, conversation, *message_ids),
            )]

    @staticmethod
    def _require(connection, scope, conversation, *, opened):
        row = connection.execute(
            """SELECT * FROM framework_personal_sessions
               WHERE workspace_id=? AND account_id=? AND conversation_id=?""", (*scope, conversation),
        ).fetchone()
        if row is None:
            raise ValueError("framework.session_not_found")
        if opened and row["state"] != "open":
            raise ValueError("framework.session_closed")
        return row

    def _list(self, scope, request):
        if request.keys() != {"state", "cursor"} or request["state"] not in ("open", "closed"):
            raise ValueError("framework.session_invalid")
        cursor = request["cursor"]
        params = (*scope, request["state"])
        before = ""
        if cursor is not None:
            parsed = re.fullmatch(r"([0-9]{1,16}):([0-9a-f]{32})", cursor) if isinstance(cursor, str) else None
            if parsed is None:
                raise ValueError("framework.session_invalid")
            before = "AND (created_at_unix_ms,conversation_id)<(?,?)"
            params += (int(parsed[1]), parsed[2])
        with closing(self._history._connect()) as connection:
            rows = connection.execute(
                f"""SELECT * FROM framework_personal_sessions WHERE workspace_id=? AND account_id=?
                    AND state=? {before} ORDER BY created_at_unix_ms DESC,conversation_id DESC LIMIT ?""",
                (*params, HISTORY_PAGE_SIZE + 1),
            ).fetchall()
        page = rows[:HISTORY_PAGE_SIZE]
        return {"sessions": [_summary(row) for row in page],
                "next_cursor": (f"{page[-1]['created_at_unix_ms']}:{page[-1]['conversation_id']}"
                                if len(rows) > HISTORY_PAGE_SIZE else None)}

    def _mutate(self, scope, operation, request):
        fields = {"create": {"mutation_id", "target", "title"},
                  "rename": {"mutation_id", "session", "title", "expected_revision"},
                  "close": {"mutation_id", "session", "expected_revision"}}.get(operation)
        if request.keys() != fields or not _hex(request.get("mutation_id"), _HEX_32):
            raise ValueError("framework.session_invalid")
        mutation = request["mutation_id"]
        if operation == "create":
            if request["target"] != {"kind": "beichen"}:
                raise ValueError("framework.session_invalid")
        else:
            session, revision = request["session"], request["expected_revision"]
            if (not isinstance(session, dict) or session.keys() != {"authority", "source_workspace_id", "conversation_id"}
                    or not _hex(session["conversation_id"], _HEX_32) or type(revision) is not int
                    or not 1 <= revision < 2**63):
                raise ValueError("framework.session_invalid")
            if session["authority"] != "framework" or session["source_workspace_id"] != scope[0]:
                raise ValueError("framework.session_denied")
        canonical = {**request, "operation": operation}
        if "title" in request:
            title = request["title"]
            if not isinstance(title, str) or "\0" in title or re.search(r"[\ud800-\udfff]", title):
                raise ValueError("framework.session_invalid")
            canonical["title"] = title.strip(_NATIVE_TITLE_TRIM)
            if not 1 <= len(canonical["title"]) <= 128:
                raise ValueError("framework.session_invalid")
        encoded = json.dumps(canonical, sort_keys=True, separators=(",", ":"))
        with closing(self._history._connect()) as connection, connection:
            connection.execute("BEGIN IMMEDIATE")
            old = connection.execute(
                """SELECT canonical_request, receipt FROM framework_personal_session_receipts
                   WHERE workspace_id=? AND account_id=? AND mutation_id=?""", (*scope, mutation),
            ).fetchone()
            if old is not None:
                if old["canonical_request"] != encoded:
                    raise ValueError("framework.session_mutation_conflict")
                return json.loads(old["receipt"])
            now = time.time_ns() // 1_000_000
            if operation == "create":
                while True:
                    conversation = secrets.token_hex(16)
                    if connection.execute(
                        """SELECT 1 FROM conversation_sessions WHERE workspace_id=? AND session_id=?
                           UNION ALL SELECT 1 FROM framework_personal_sessions
                           WHERE workspace_id=? AND conversation_id=? LIMIT 1""",
                        (scope[0], conversation, scope[0], conversation),
                    ).fetchone() is None:
                        break
                connection.execute("INSERT INTO framework_personal_sessions VALUES (?,?,?,?,'open',1,?,?)",
                                   (*scope, conversation, canonical["title"], now, now))
            else:
                conversation = session["conversation_id"]
                row = self._require(connection, scope, conversation, opened=True)
                if row["revision"] != revision:
                    raise ValueError("framework.session_revision_conflict")
                connection.execute(
                    """UPDATE framework_personal_sessions SET title=?,state=?,revision=revision+1,
                       updated_at_unix_ms=MAX(updated_at_unix_ms,?)
                       WHERE workspace_id=? AND account_id=? AND conversation_id=?""",
                    (canonical.get("title", row["title"]), "closed" if operation == "close" else "open",
                     now, *scope, conversation),
                )
            receipt = {"mutation_id": mutation,
                       "session": _summary(self._require(connection, scope, conversation, opened=False))}
            connection.execute("INSERT INTO framework_personal_session_receipts VALUES (?,?,?,?,?)",
                               (*scope, mutation, encoded, json.dumps(receipt, separators=(",", ":"))))
            return receipt
