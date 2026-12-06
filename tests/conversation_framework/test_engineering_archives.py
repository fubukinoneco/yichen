from pathlib import Path
import zipfile

import pytest

from core.conversation_framework import engineering_files
from core.conversation_framework.engineering_files import ProjectFiles
from core.conversation_framework.engineering_tools import EngineeringUnavailable


def _files(root, name, *, protect=lambda _: None):
    info = root.stat()
    return ProjectFiles(root, root_identity=(info.st_dev, info.st_ino), relative=Path(name),
                        assert_current=lambda: None, protect=protect)


def test_zip_listing_and_exact_member_text_keep_their_readonly_contract(tmp_path, monkeypatch):
    archive_path = tmp_path / "bundle.rar"
    content = b"one\ntwo\nthree\n"
    with zipfile.ZipFile(archive_path, "w") as archive:
        archive.writestr("notes/", b"")
        archive.writestr("notes/a.txt", content)
    original = archive_path.read_bytes()
    files = _files(tmp_path, archive_path.name)

    def no_member_read(*args, **kwargs):
        pytest.fail("ZIP listing must not open or extract members")

    with monkeypatch.context() as patch:
        patch.setattr(zipfile.ZipFile, "open", no_member_read)
        assert files.zip({"limit": 1}, read_text=False) == {
            "path": archive_path.name, "entries": [{"name": "notes/", "size_bytes": 0, "directory": True}],
            "next_offset": 1,
        }
        assert files.zip({"offset": 1}, read_text=False) == {
            "path": archive_path.name,
            "entries": [{"name": "notes/a.txt", "size_bytes": len(content), "directory": False}],
            "next_offset": None,
        }

    assert files.zip({"member": "notes/a.txt", "start_line": 2, "max_lines": 1}, read_text=True) == {
        "path": archive_path.name, "member": "notes/a.txt", "content": "two\n", "start_line": 2,
        "next_start_line": 3, "size_bytes": len(content),
    }
    assert list(tmp_path.iterdir()) == [archive_path]
    assert archive_path.read_bytes() == original


@pytest.mark.parametrize(("header", "archive_format", "label"), [
    (b"Rar!\x1a\x07\x00", "rar", "RAR"),
    (b"Rar!\x1a\x07\x01\x00", "rar", "RAR"),
    (b"7z\xbc\xaf\x27\x1c", "7z", "7z"),
])
def test_unsupported_archive_signature_does_not_invoke_zip_listing(tmp_path, monkeypatch, header, archive_format, label):
    archive_path = tmp_path / "mislabeled.zip"
    archive_path.write_bytes(header)
    files = _files(tmp_path, archive_path.name)
    with pytest.raises(EngineeringUnavailable, match="engineering_zip_invalid"):
        files.zip({"member": "a.txt"}, read_text=True)

    def no_zip_parser(*args, **kwargs):
        pytest.fail("unsupported signatures must not fall back to the ZIP parser")

    monkeypatch.setattr(zipfile, "ZipFile", no_zip_parser)
    result = files.zip({}, read_text=False)
    assert set(result) == {"path", "format", "status", "message"}
    assert result["path"] == archive_path.name
    assert result["format"] == archive_format and result["status"] == "unsupported"
    assert label in result["message"] and "不支持" in result["message"]


@pytest.mark.parametrize(("name", "content"), [
    ("fake.rar", b"Rar!\x1a\x07"),
    ("fake.7z", b"ordinary text"),
])
def test_archive_recognition_does_not_trust_filename_or_partial_signature(tmp_path, name, content):
    (tmp_path / name).write_bytes(content)
    with pytest.raises(EngineeringUnavailable, match="engineering_zip_invalid"):
        _files(tmp_path, name).zip({}, read_text=False)


def test_zip_listing_still_enforces_the_archive_size_limit(tmp_path, monkeypatch):
    archive_path = tmp_path / "large.zip"
    with zipfile.ZipFile(archive_path, "w") as archive:
        archive.writestr("note.txt", b"content")
    monkeypatch.setattr(engineering_files, "MAX_ZIP_BYTES", 8)

    with pytest.raises(EngineeringUnavailable, match="engineering_zip_limit"):
        _files(tmp_path, archive_path.name).zip({}, read_text=False)


def test_identification_uses_the_existing_path_protection(tmp_path):
    archive_path = tmp_path / "forbidden.7z"
    archive_path.write_bytes(b"7z\xbc\xaf\x27\x1c")

    def deny(path):
        assert path == archive_path
        raise EngineeringUnavailable("engineering_protected_path")

    with pytest.raises(EngineeringUnavailable, match="engineering_protected_path"):
        _files(tmp_path, archive_path.name, protect=deny).zip({}, read_text=False)
