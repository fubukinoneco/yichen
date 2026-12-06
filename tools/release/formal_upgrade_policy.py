"""Read the Windows 0.2.0 baseline review and its two retained Setup sources."""
from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[2]
TARGET_VERSION = "0.2.0"
SETUP_SOURCE_VERSION = "0.1.8"
REVIEW_FILE = "architecture/reviewed_formal_upgrade_0_2_0.json"
SETUP_SOURCES_FILE = "architecture/reviewed_browser_module_v2_upgrade_sources.json"
INVALID = "release.formal_upgrade_review_invalid"
REVIEW_REQUIRED = "release.formal_upgrade_review_required"
HEX = re.compile(r"[a-f0-9]{64}")


def targets(version: object) -> bool:
    return isinstance(version, str) and re.match(r"^0\.2\.0(?:$|[+-])", version) is not None


def _sha(value: object) -> bool:
    return isinstance(value, str) and HEX.fullmatch(value) is not None


def _json(path: Path) -> dict:
    def unique(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError(INVALID)
        return value

    doc = json.loads(path.read_bytes(), object_pairs_hook=unique)
    if not isinstance(doc, dict):
        raise ValueError(INVALID)
    return doc


def _digest(document: dict) -> str:
    canonical = json.dumps(document, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False)
    return hashlib.sha256(canonical.encode("utf-8")).hexdigest()


@dataclass(frozen=True)
class FormalUpgradePolicy:
    setup_builds: tuple[str, str]
    target_support_sha256: str

    @property
    def candidate_sources(self) -> list[str]:
        return list(self.setup_builds)

    @property
    def online_sources(self) -> list[str]:
        return []

    @property
    def desktop_manifest_sha256(self) -> None:
        return None

    def require_candidate(self, manifest: dict) -> None:
        activation = manifest.get("activation")
        if (manifest.get("version") != TARGET_VERSION or manifest.get("schema_version") != 2
                or manifest.get("release_channel") != "internal" or manifest.get("package_profile") != "internal"
                or manifest.get("release_role") != "update" or manifest.get("distribution") != "portable-release"
                or manifest.get("temporary_auth_bypass_capable") is not False
                or not isinstance(activation, dict)
                or activation.get("startup_protocol") != 2
                or activation.get("validated_from_build_ids") != self.candidate_sources
                or not _sha(manifest.get("build_id"))
                or manifest.get("build_id") in self.candidate_sources
                or _digest(manifest.get("maintenance", {})) != self.target_support_sha256):
            raise ValueError("release.formal_upgrade_candidate_binding_mismatch")


def load_policy(root: Path = ROOT) -> FormalUpgradePolicy:
    review = _json(root / REVIEW_FILE)
    if (set(review) != {"schema_version", "target_version", "target_support_sha256"}
            or type(review["schema_version"]) is not int or review["schema_version"] != 2
            or review["target_version"] != TARGET_VERSION):
        raise ValueError(INVALID)
    support = review["target_support_sha256"]
    if support is None:
        raise ValueError(REVIEW_REQUIRED)
    if not _sha(support):
        raise ValueError(INVALID)

    setup = _json(root / SETUP_SOURCES_FILE)
    if (set(setup) != {"schema_version", "source_version", "sources"}
            or type(setup["schema_version"]) is not int or setup["schema_version"] != 1
            or setup["source_version"] != SETUP_SOURCE_VERSION or not isinstance(setup["sources"], list)
            or len(setup["sources"]) != 2):
        raise ValueError(INVALID)
    builds, manifests = [], set()
    for setup_source in setup["sources"]:
        if (not isinstance(setup_source, dict) or set(setup_source) != {"version", "build_id", "manifest_sha256", "catalog_sha256"}
                or setup_source["version"] != SETUP_SOURCE_VERSION
                or not all(_sha(setup_source[k]) for k in ("build_id", "manifest_sha256", "catalog_sha256"))
                or setup_source["build_id"] in builds or setup_source["manifest_sha256"] in manifests):
            raise ValueError(INVALID)
        builds.append(setup_source["build_id"])
        manifests.add(setup_source["manifest_sha256"])

    expected = {"schema_version": 3, "postgres_major_version": 17, "design_layout_version": 5,
                "helper": "runtime/maintenance/yichen-updater.exe",
                "owner_schema_matrix": _json(root / "architecture/release_schema_matrix.json"),
                "sidecar_schema_matrix": _json(root / "architecture/sidecar_schema_matrix.json"),
                "persistent_owner_catalog": _json(root / "architecture/persistent_owner_catalog.json")}
    if _digest(expected) != support:
        raise ValueError("release.formal_upgrade_target_support_changed")
    return FormalUpgradePolicy((builds[0], builds[1]), support)


if __name__ == "__main__":
    try:
        print(json.dumps(load_policy().candidate_sources))
    except (OSError, ValueError) as error:
        sys.exit(str(error))
