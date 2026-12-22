"""Extract one test-only Windows Setup declaration from the original 021 or 022 seal."""

import argparse
import gzip
import hashlib
import json
from pathlib import Path


HERE = Path(__file__).resolve().parent
SEALS = {
    "0.2.1": ("s21l11/build/p", "f6e6faf5d84f0a8d34173ce43bb11d0cd15aa789a892905a7512b2c2fb41f8ca",
              "5e30d2b0ab78812a504b495162b61c3bdf6947aafe8f45ac426e64bc2fd6bf04",
              "6d27602cc763e019fa0f8aa946240898630f97c30a39e55d3592bdda28916368"),
    "0.2.2": ("yichen-0.2.2-w22t06/program", "ebd87292c6b797e3afb9844a0db5cff9653b7deab99c5a9e91040ba2885ff140",
              "d2440d51ad21e98fcf7d537fe70059d181fc21585da14c92552bb9189ae919d1",
              "1420c59789874e98fed8d64d4d8068e1e5892e2a3983290eb622b18f368f84a2"),
}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", choices=SEALS, default="0.2.1")
    version = parser.parse_args().version
    program, manifest, build, support = SEALS[version]
    raw = (HERE.parents[3] / "build" / program / "yichen-release-manifest.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != manifest:
        raise ValueError("historical manifest bytes changed")
    release = json.loads(raw)
    if release["version"] != version or release["build_id"] != build:
        raise ValueError("historical release identity changed")
    data = json.dumps(release["maintenance"], separators=(",", ":"), sort_keys=True, ensure_ascii=False).encode("utf-8")
    if hashlib.sha256(data).hexdigest() != support:
        raise ValueError("historical support declaration changed")
    with (HERE / f"reviewed-{version.replace('.', '')}-maintenance.json.gz").open("xb") as artifact:
        artifact.write(gzip.compress(data, mtime=0))
