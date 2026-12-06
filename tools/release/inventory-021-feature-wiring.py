"""Inventory actual sealed tool registrations and dependency edges, not behavioral acceptance."""
import argparse
import hashlib
import importlib
from pathlib import Path
import re

from release_source_inputs import ROOT, _decode_json, plain, write_new_json

inv = importlib.import_module("check-version-inventory")
PREDECESSOR = "c680db7dc080988003b8e05d99285628ded14f1cf4f2f024f6c7540bfdfa51ae"


def registered(inventory):
    def read(path):
        row = inventory.files[path.casefold()]
        actual = plain(inventory.root / row.path)
        if not 0 < row.size <= 4 * 1024**2 or actual.stat().st_size != row.size:
            raise ValueError("unbounded registration: " + path)
        with actual.open("rb") as stream:
            raw = stream.read(row.size + 1)
        if len(raw) != row.size or hashlib.sha256(raw).hexdigest() != row.sha256:
            raise ValueError("registration no longer matches its sealed bytes: " + path)
        return _decode_json(raw)

    artifacts = read("dependency-catalog.json")["artifacts"]
    dependencies = {row["id"]: sorted(row["depends_on"]) for row in artifacts}
    if len(dependencies) != len(artifacts) or any(key not in dependencies for edges in dependencies.values() for key in edges):
        raise ValueError("duplicate dependency or missing edge")
    tools, copies = {}, {}
    for path in sorted(inventory.files):
        if not re.fullmatch(r"(?:runtime/(?:beichen|llm-workbench)-sidecar/_internal/)?tool_packages/[^/]+/manifest\.json", path):
            continue
        row = read(path)
        owner = path.split("tool_packages/")[0] or "desktop/"
        names = sorted(t["name"] for t in row["tools"])
        if row["package_id"] != path.split("/")[-2] or len(set(names)) != len(names):
            raise ValueError("mismatched tool registration: " + path)
        tools[owner + row["package_id"]] = {"version": row["package_version"], "names": names,
                                             "manifest_sha256": inventory.files[path].sha256}
        copies.setdefault(row["package_id"], {})[owner] = inventory.files[path].sha256
    if not tools or not dependencies:
        raise ValueError("empty sealed registrations")
    return {**inv.identity(inventory), "dependency_edges": dependencies, "tool_registrations": tools,
            "different_owner_copies_for_review": {k: v for k, v in copies.items() if len(set(v.values())) > 1}}


def changes(a, b):
    return {"added": sorted(b.keys() - a.keys()), "missing": sorted(a.keys() - b.keys()),
            "changed": sorted(k for k in a.keys() & b.keys() if a[k] != b[k])}


def tool_changes(source, target):
    result = {}
    for owner in sorted(source.keys() | target.keys()):
        old = set(source.get(owner, {}).get("names", ()))
        new = set(target.get(owner, {}).get("names", ()))
        if old != new:
            result[owner] = {"missing": sorted(old - new), "added": sorted(new - old)}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=ROOT / "build/v020a01")
    parser.add_argument("--target", type=Path)
    parser.add_argument("--target-manifest-sha256")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = plain(args.output.absolute())
    if not out.is_relative_to(ROOT / ".validation") or out.suffix != ".json":
        raise ValueError("new .validation JSON required")
    source = inv.read_inventory(args.source)
    if source.digest != PREDECESSOR or source.version != "0.2.0":
        raise ValueError("not the original 0.2.0")
    report = {"scope": "sealed_registrations_only", "behavior_tested": False, "source": registered(source)}
    if bool(args.target) != bool(args.target_manifest_sha256):
        raise ValueError("pin the exact target manifest")
    if args.target:
        target = inv.read_inventory(args.target)
        if target.digest != args.target_manifest_sha256 or target.version != "0.2.1":
            raise ValueError("target identity differs")
        report["target"] = registered(target)
        report["delta_for_review"] = {k: changes(report["source"][k], report["target"][k])
                                      for k in ("dependency_edges", "tool_registrations")}
        report["delta_for_review"]["tool_names_by_owner"] = tool_changes(
            report["source"]["tool_registrations"], report["target"]["tool_registrations"])
    write_new_json(out, report)
    print("Registered dependencies:", len(report["source"]["dependency_edges"]),
          "owner/package pairs:", len(report["source"]["tool_registrations"]),
          "behavior tested: no")


if __name__ == "__main__":
    main()
