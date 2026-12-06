"""Publisher-only provenance and no-admission contracts without third-party payloads."""
from __future__ import annotations

import hashlib
import importlib
from io import BytesIO
import json
from pathlib import Path
import tarfile
from zipfile import ZipFile

import pytest


@pytest.fixture
def tools(monkeypatch):
    monkeypatch.syspath_prepend(str(Path(__file__).resolve().parents[2] / "tools/release"))
    return importlib.import_module("prepare_sovits_source_wheels"), importlib.import_module("prepare_sovits_dependency_candidate")


def sdist(*members):
    output = BytesIO()
    with tarfile.open(fileobj=output, mode="w:gz") as stream:
        for name, content in members:
            info = tarfile.TarInfo(name)
            info.size = len(content)
            stream.addfile(info, BytesIO(content))
    return output.getvalue()


@pytest.mark.parametrize("bad", ["distance/../escape.py", "distance/NUL.txt", "distance/setup.py.", "distance/SETUP.py"])
def test_source_projection_rejects_path_aliases_before_writing(tools, tmp_path, bad):
    build, _ = tools
    output = tmp_path / "extract"
    with pytest.raises(ValueError, match="unexpected archive member"):
        build.extract_source(sdist(("distance/setup.py", b"pass"), (bad, b"no")), output, "distance")
    assert not output.exists()


def test_source_projection_preserves_pinned_source_without_activating_embedded_git(tools, tmp_path):
    build, _ = tools
    raw = sdist(("distance/setup.py", b"pass"), ("distance/.git/config", b"not activated"))
    archive = tmp_path / "Distance-0.1.3.tar.gz"
    archive.write_bytes(raw)
    pin = {"name": archive.name, "size_bytes": len(raw), "sha256": hashlib.sha256(raw).hexdigest()}
    root = build.extract_source(build.verified_input(archive, pin), tmp_path / "source", "distance")
    assert (root / "setup.py").read_bytes() == b"pass"
    assert not (root / ".git").exists()
    pin["sha256"] = "0" * 64
    with pytest.raises(ValueError, match="pinned input mismatch"):
        build.verified_input(archive, pin)


def test_unhosted_wheel_has_no_fabricated_url_or_production_admission(tools, tmp_path):
    build, candidate = tools
    filename, dist_info = build.wheel_identity("g2p-en")
    wheel = tmp_path / filename
    with ZipFile(wheel, "w") as archive:
        archive.writestr(f"{dist_info}/METADATA", "Metadata-Version: 2.4\nName: g2p_en\nVersion: 2.1.0+yichen.1\n")
        archive.writestr(f"{dist_info}/licenses/LICENSE", "Original notice")
    item = {"sha256": hashlib.sha256(wheel.read_bytes()).hexdigest(), "size_bytes": wheel.stat().st_size}
    row = candidate.wheel_row("g2p-en", "2.1.0+yichen.1", item, wheel, publisher=True)
    assert row["source_kind"] == "publisher"
    assert set(row["artifact"]) == {"name", "sha256", "size_bytes"}
    assert row["wheel_notice_members"] == [f"{dist_info}/licenses/LICENSE"]
    assert "publisher_wheel_asset_binding_required" in candidate.BLOCKERS
    assert "third_party_notice_and_license_review_required" in candidate.BLOCKERS
    with pytest.raises(ValueError, match="invalid wheel identity"):
        candidate.wheel_row("../../distance", "0.1.3", item, wheel, publisher=True)
    for name, version, path in [
        ("g2p-en", "2.1.0", wheel),
        ("g2p-en", "2.1.0+yichen.1", tmp_path / "g2p_en-2.1.0-py3-none-any.whl"),
        ("unreviewed", "2.1.0+yichen.1", wheel),
        ("distance", "0.1.3", tmp_path / "distance-0.1.3-py3-none-any.whl"),
    ]:
        with pytest.raises(ValueError, match="unreviewed publisher wheel identity"):
            candidate.wheel_row(name, version, item, path, publisher=True)


def test_closed_candidate_requires_91_distinct_wheels_without_obsolete_distributions(tools):
    build, candidate = tools
    names = set(build.SOURCES) | {f"vendor-{i}" for i in range(88)}

    def rows(distributions):
        return [{"distribution": name, "artifact": {"name": f"{name}.whl"},
                 "source_kind": "publisher" if name in build.SOURCES else "official"} for name in distributions]

    candidate.validate_closed_inventory(rows(names), names)
    for rejected in (names | {"extra"}, names - {"vendor-0"}, names - {"vendor-0"} | {"distance"},
                     names - {"vendor-0"} | {"wordsegment"}):
        with pytest.raises(ValueError, match="91 distinct reviewed wheels"):
            candidate.validate_closed_inventory(rows(rejected), rejected)
    duplicate = rows(names)
    duplicate[0]["artifact"] = duplicate[1]["artifact"]
    with pytest.raises(ValueError, match="91 distinct reviewed wheels"):
        candidate.validate_closed_inventory(duplicate, names)


def test_install_receipt_records_only_exact_pinned_versions_and_known_base_bootstrap(tools, tmp_path):
    _, candidate = tools
    python = tmp_path / "env/Scripts/python.exe"
    python.parent.mkdir(parents=True)
    python.write_bytes(b"fixture, not executable")
    rows = [{"distribution": "g2p-en", "version": "2.1.0+yichen.1"}]
    versions = {**candidate.BASE_VENV_BOOTSTRAP, "g2p_en": "2.1.0+yichen.1"}
    (tmp_path / "pip-check.log").write_text("No broken requirements found.\n", encoding="utf-8")

    def write_versions(extra):
        (tmp_path / "versions.log").write_text(json.dumps([{"name": name, "version": version}
            for name, version in {**versions, **extra}.items()]), encoding="utf-8")

    write_versions({"unlocked": "1.0"})
    with pytest.raises(ValueError, match="installed distribution set"):
        candidate.record_install_receipt(tmp_path, tmp_path / "base/python.exe", rows)
    assert not (tmp_path / "install-receipt.json").exists()
    write_versions({})
    candidate.record_install_receipt(tmp_path, tmp_path / "base/python.exe", rows)
    receipt = json.loads((tmp_path / "install-receipt.json").read_text(encoding="utf-8"))
    assert receipt["pinned_wheels"] == 1 and receipt["release_admission"] == "blocked"
