"""Extract the historical, test-only owner-forward contract from its exact seal."""

import gzip
import hashlib
import json
from pathlib import Path


HERE = Path(__file__).resolve().parent
RAW_SHA256 = "16e818fa312aa2e89f86278c531fadb345d5eaf7db07a4d6bddbe67dbc8709c7"
BUILD = "cd831e3000edb347933a56bf2c5ecc85e871c4b78e2875666509d31078cb5c58"

if __name__ == "__main__":
    raw = (HERE.parents[3] / "build/v019a02/yichen-release-manifest.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != RAW_SHA256:
        raise ValueError("historical manifest bytes changed")
    release = json.loads(raw)
    if release["version"] != "0.1.9" or release["build_id"] != BUILD:
        raise ValueError("historical release identity changed")
    data = json.dumps(release["maintenance"], separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")
    (HERE / "reviewed-019-maintenance.json.gz").write_bytes(gzip.compress(data, mtime=0))
