"""Read bounded first-party browser receipts from an isolated prompt trace."""

from __future__ import annotations

import hashlib
from html.parser import HTMLParser
import json
from pathlib import Path
import sqlite3
import sys
import zlib


class FirstParagraph(HTMLParser):
    def __init__(self):
        super().__init__()
        self.active = False
        self.finished = False
        self.parts = []

    def handle_starttag(self, tag, attrs):
        if tag == "p" and not self.finished:
            self.active = True

    def handle_endtag(self, tag):
        if tag == "p" and self.active:
            self.active = False
            self.finished = True

    def handle_data(self, data):
        if self.active:
            self.parts.append(data)


def first_paragraph(fragment):
    if not isinstance(fragment, str):
        return None
    parser = FirstParagraph()
    parser.feed(fragment)
    return "".join(parser.parts).strip() if parser.finished else None


def read_evidence(database: Path, started_at: str) -> list[dict]:
    allowed = (Path.cwd() / "runtime_state").resolve()
    database = database.resolve()
    assert database.is_relative_to(allowed)
    assert database.name == "full_trace.sqlite3"
    assert database.relative_to(allowed).parts[0].startswith("packaged-two-peer-")
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        rows = connection.execute(
            "SELECT payload_codec, payload, payload_sha256 FROM prompt_snapshots "
            "WHERE julianday(created_at) >= julianday(?) ORDER BY created_at LIMIT 129",
            (started_at,),
        ).fetchall()
    assert len(rows) < 129, "The isolated browser trace exceeded its bounded read"
    evidence: dict[str, dict] = {}
    for codec, encoded, digest in rows:
        assert codec in {"json", "json+zlib"}
        raw = zlib.decompress(encoded) if codec == "json+zlib" else encoded
        assert len(raw) <= 8 * 1024 * 1024
        assert hashlib.sha256(raw).hexdigest() == digest
        snapshot = json.loads(raw)
        # V3 references point to unchanged earlier messages. Newly received
        # tool messages are retained in full in at least one snapshot.
        for message in snapshot.get("messages", []):
            if not message or message.get("role") != "tool":
                continue
            for content in message.get("content", []):
                if content.get("type") != "text":
                    continue
                try:
                    result = json.loads(content["text"]).get("output", {})
                except (ValueError, KeyError, AttributeError):
                    continue
                if not isinstance(result, dict):
                    continue
                tool_id = result.get("tool_id", "")
                if not tool_id.startswith("browser.service."):
                    continue
                command = result.get("output") or {}
                data = command.get("outcome", {}).get("data", {})
                context = data.get("context", {})
                observation = data.get("observation") or {}
                cleanup = data.get("cleanup") or {}
                error = result.get("error") or {}
                safe = error.get("safe_params") or {}
                evidence[message["tool_call_id"]] = {
                    "run_id": snapshot["run_id"],
                    "provider_call_id": message["tool_call_id"],
                    "tool_id": tool_id,
                    "status": result.get("status"),
                    "disposition": context.get("disposition") or safe.get("browser_disposition"),
                    "receipt_ref": context.get("receipt_ref") or safe.get("receipt_ref"),
                    "error_code": error.get("code"),
                    "observation_summary": observation.get("summary"),
                    "observation_artifact": observation.get("artifact", {}).get("artifact_ref"),
                    "cleanup_disposition": cleanup.get("disposition"),
                    "dom_first_paragraph": first_paragraph(data.get("fragment"))
                    if tool_id == "browser.service.browser_dom_source_fragment" and data.get("offset_bytes") == 0 else None,
                }
    return list(evidence.values())


if __name__ == "__main__":
    print(json.dumps(read_evidence(Path(sys.argv[1]), sys.argv[2]), ensure_ascii=True))
