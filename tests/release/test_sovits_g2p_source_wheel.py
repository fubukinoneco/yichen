"""Negative provenance controls without storing third-party payloads in source."""
from __future__ import annotations

import base64
import csv
import hashlib
from io import BytesIO, StringIO
from zipfile import ZipFile

import pytest

from test_sovits_dependency_candidate import tools


@pytest.fixture
def wheels(tools):
    build, _ = tools
    filename, dist_info = build.wheel_identity("g2p-en")
    old_dist_info = "g2p_en-2.1.0.dist-info"
    runtime = {member: b"same runtime/data" for member in build.G2P_RUNTIME}
    wheel_header = b"Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n"
    license_bytes = b"synthetic original license"
    retained = {"top_level.txt": b"g2p_en\n", "WHEEL": wheel_header}
    reference = BytesIO()
    with ZipFile(reference, "w") as archive:
        for name, data in {**runtime, **{f"{old_dist_info}/{k}": v for k, v in retained.items()}}.items():
            archive.writestr(name, data)
        archive.writestr(f"{old_dist_info}/METADATA",
                         "Name: g2p-en\nVersion: 2.1.0\nAuthor: fixture\nRequires-Dist: distance (>=0.1.3)\n")
        archive.writestr(f"{old_dist_info}/LICENSE.txt", license_bytes)
    metadata = ("Name: g2p_en\nVersion: 2.1.0+yichen.1\nAuthor: fixture\n"
                "License-File: LICENSE\nLicense-File: NOTICE.yichen\n"
                + "".join(f"Requires-Dist: {requirement}\n" for requirement in build.G2P_REQUIREMENTS))
    new_members = {**retained, "METADATA": metadata.encode("ascii"),
                   "licenses/LICENSE": license_bytes, "licenses/NOTICE.yichen": build.g2p_change_notice()}
    members = {**runtime, **{f"{dist_info}/{k}": v for k, v in new_members.items()}}
    with ZipFile(reference) as original:
        yield filename, dist_info, members, original, license_bytes


def write_wheel(path, dist_info, members):
    with ZipFile(path, "w") as archive:
        for name, data in members.items():
            archive.writestr(name, data)
    with ZipFile(path, "a") as archive:
        record = dist_info + "/RECORD"
        output = StringIO()
        rows = csv.writer(output)
        for name in [*members, record]:
            if name == record:
                rows.writerow((record, "", ""))
            else:
                digest = base64.urlsafe_b64encode(hashlib.sha256(members[name]).digest()).decode("ascii").rstrip("=")
                rows.writerow((name, "sha256=" + digest, len(members[name])))
        archive.writestr(record, output.getvalue())


def test_publisher_candidate_revalidates_wheel_against_pinned_reference(tools, tmp_path, wheels):
    build, candidate = tools
    filename, dist_info, members, reference, license_bytes = wheels
    path = tmp_path / filename
    write_wheel(path, dist_info, members)
    receipt = build.wheel_receipt(path, "g2p-en", license_bytes, reference=reference)
    row = candidate.publisher_wheel_row("g2p-en", receipt, tmp_path, reference)
    assert row["publisher_build"] == receipt
    assert set(receipt["runtime_members_sha256"]) == build.G2P_RUNTIME
    assert row["wheel_notice_members"] == [dist_info + "/licenses/LICENSE", dist_info + "/licenses/NOTICE.yichen"]
    wrong_source = {**receipt, "source": {**receipt["source"], "sha256": "0" * 64}}
    with pytest.raises(ValueError, match="publisher wheel provenance changed"):
        candidate.publisher_wheel_row("g2p-en", wrong_source, tmp_path, reference)
    changed_receipt = {**receipt, "sha256": "0" * 64}
    with pytest.raises(ValueError, match="receipt differs from validated bytes"):
        candidate.publisher_wheel_row("g2p-en", changed_receipt, tmp_path, reference)


@pytest.mark.parametrize("member,changed,error", [
    ("g2p_en/g2p.py", b"modified code", "runtime/data changed"),
    ("g2p_en/checkpoint20.npz", b"modified data", "runtime/data changed"),
    ("g2p_en/extra.py", b"unexpected code", "unexpected runtime/data"),
    ("licenses/LICENSE", None, "missing g2p_en Apache or change notice"),
    ("licenses/NOTICE.yichen", None, "missing g2p_en Apache or change notice"),
    ("licenses/NOTICE.yichen", b"false provenance", "change notice mismatch"),
])
def test_changed_payload_or_missing_notices_fail_even_with_fresh_record(tools, tmp_path, wheels, member, changed, error):
    build, _ = tools
    filename, dist_info, members, reference, license_bytes = wheels
    member = f"{dist_info}/{member}" if member.startswith("licenses/") else member
    if changed is None:
        del members[member]
    else:
        members[member] = changed
    path = tmp_path / filename
    write_wheel(path, dist_info, members)
    with pytest.raises(ValueError, match=error):
        build.wheel_receipt(path, "g2p-en", license_bytes, reference=reference)


def test_patch_changes_only_two_setup_fields_and_retains_original_bytes(tools, tmp_path, wheels):
    build, _ = tools
    _, _, members, reference, license_bytes = wheels
    (tmp_path / "g2p_en").mkdir()
    for member in build.G2P_RUNTIME:
        (tmp_path / member).write_bytes(members[member])
    setup = tmp_path / "setup.py"
    setup.write_bytes(b"setup(\n  version = '2.1.0',\n  install_requires = [\n    'distance>=0.1.3',\n    'nltk>=3.2.4',\n  ],\n)\n")
    assert build.prepare_g2p_source(tmp_path, reference) == license_bytes
    assert setup.read_bytes() == b"setup(\n  version = '2.1.0+yichen.1',\n  install_requires = [\n    'nltk>=3.2.4',\n  ],\n)\n"
    assert (tmp_path / "LICENSE").read_bytes() == license_bytes
    assert (tmp_path / "NOTICE.yichen").read_bytes() == build.g2p_change_notice()
    assert all((tmp_path / member).read_bytes() == members[member] for member in build.G2P_RUNTIME)
    with pytest.raises(ValueError, match="no longer matches the reviewed patch"):
        build.prepare_g2p_source(tmp_path, reference)
