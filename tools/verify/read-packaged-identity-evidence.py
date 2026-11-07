"""Read one normalized identity proof from isolated acceptance data, without message content."""

from __future__ import annotations

import json
from pathlib import Path
import sqlite3
import sys
import zlib


def read_evidence(database: Path, workspace: str, member: str, message: str,
                  *, require_match: bool = True) -> dict:
    allowed = (Path.cwd() / "runtime_state").resolve()
    database = database.resolve(strict=True)
    assert database.is_relative_to(allowed)
    assert database.name == "experience_journal.sqlite3"
    assert database.relative_to(allowed).parts[0].startswith("packaged-two-peer-")
    expected = ":".join((workspace, member, message))
    found = []
    maximum = 8 * 1024 * 1024
    with sqlite3.connect(database.as_uri() + "?mode=ro", uri=True) as connection:
        rows = connection.execute(
            "SELECT payload_codec,payload FROM experience_entries "
            "WHERE kind=? ORDER BY sequence LIMIT 1025", ("perception.message",)
        ).fetchall()
    assert len(rows) < 1025, "The isolated journal exceeded its bounded read"
    for codec, encoded in rows:
        assert len(encoded) <= maximum
        if codec == "json":
            raw = bytes(encoded)
        elif codec == "json+zlib":
            decoder = zlib.decompressobj()
            raw = decoder.decompress(encoded, maximum + 1)
            assert decoder.eof and not decoder.unused_data and not decoder.unconsumed_tail
        else:
            raise ValueError("Unsupported journal payload codec")
        assert len(raw) <= maximum
        snapshot = json.loads(raw)["content"]["inline_snapshot"]
        proof = snapshot.get("source_proof", {})
        if proof.get("external_message_id") != expected:
            continue
        path, actor = snapshot["path"], snapshot["actor"]
        identity, governance = snapshot["identity"], snapshot["governance"]
        found.append({
            "ingress_domain": path["ingress_domain"],
            "endpoint": path["stable_endpoint"],
            "account_id": actor["channel_account_id"],
            "channel_role": actor.get("channel_role"),
            "identity_status": identity["status"],
            "canonical_person_id": identity.get("canonical_subject_id"),
            "governance_status": governance["status"],
            "administrative_identity": governance.get("administrative_identity"),
            "source_proof": {key: proof.get(key) for key in (
                "adapter", "connector_id", "protocol", "external_message_id", "normalization_version"
            )},
        })
    if not require_match:
        assert not found, "A guest-directed private message entered the host's memory"
        return {"matching_perception_entries": 0}
    assert len(found) == 1, "Expected exactly one matching normalized message"
    return found[0]


if __name__ == "__main__":
    assert len(sys.argv) in {5, 6}
    assert len(sys.argv) == 5 or sys.argv[5] == "--absent"
    print(json.dumps(read_evidence(Path(sys.argv[1]), *sys.argv[2:5],
                                  require_match=len(sys.argv) == 5), ensure_ascii=True))
