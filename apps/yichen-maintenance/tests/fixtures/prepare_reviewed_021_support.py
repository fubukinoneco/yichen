"""Extract the historical Windows Setup contract from the exact archived 0.2.1 seal."""

import gzip
import hashlib
import json
from pathlib import Path


HERE = Path(__file__).resolve().parent
RAW_SHA256 = "f6e6faf5d84f0a8d34173ce43bb11d0cd15aa789a892905a7512b2c2fb41f8ca"
BUILD = "5e30d2b0ab78812a504b495162b61c3bdf6947aafe8f45ac426e64bc2fd6bf04"
SUPPORT = "6d27602cc763e019fa0f8aa946240898630f97c30a39e55d3592bdda28916368"


if __name__ == "__main__":
    raw = (HERE.parents[3] / "build/s21l11/build/p/yichen-release-manifest.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != RAW_SHA256:
        raise ValueError("historical manifest bytes changed")
    release = json.loads(raw)
    if release["version"] != "0.2.1" or release["build_id"] != BUILD:
        raise ValueError("historical release identity changed")
    data = json.dumps(release["maintenance"], separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")
    if hashlib.sha256(data).hexdigest() != SUPPORT:
        raise ValueError("historical support declaration changed")
    with (HERE / "reviewed-021-maintenance.json.gz").open("xb") as artifact:
        artifact.write(gzip.compress(data, mtime=0))
