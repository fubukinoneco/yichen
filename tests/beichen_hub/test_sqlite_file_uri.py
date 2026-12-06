from __future__ import annotations

import os
import sqlite3
from contextlib import closing
from pathlib import Path, PureWindowsPath
from types import SimpleNamespace

import pytest

from core.beichen_hub.xingshi_graph import sqlite_database


class _WindowsPathWithoutFilesystem(PureWindowsPath):
    def resolve(self):
        return self


@pytest.mark.parametrize(
    ("path", "expected"),
    [
        ("C:\\data\\source #?%\u96ea.sqlite3", "file:///C:/data/source%20%23%3F%25%E9%9B%AA.sqlite3"),
        ("\\\\?\\C:\\data\\source #?%\u96ea.sqlite3", "file:///C:/data/source%20%23%3F%25%E9%9B%AA.sqlite3"),
        ("\\\\host\\share\\source #?%\u96ea.sqlite3", "file:////host/share/source%20%23%3F%25%E9%9B%AA.sqlite3"),
        ("\\\\?\\UNC\\host\\share\\source #?%\u96ea.sqlite3", "file:////host/share/source%20%23%3F%25%E9%9B%AA.sqlite3"),
    ],
    ids=["drive", "extended_drive", "unc", "extended_unc"],
)
def test_windows_uri_normalizes_namespace_before_escaping_without_network_access(monkeypatch, path, expected):
    monkeypatch.setattr(sqlite_database, "Path", _WindowsPathWithoutFilesystem)
    monkeypatch.setattr(sqlite_database, "os", SimpleNamespace(name="nt"))
    assert sqlite_database.sqlite_file_uri(path) == expected


@pytest.mark.parametrize(
    "extended_path",
    [False, pytest.param(True, marks=pytest.mark.skipif(os.name != "nt", reason="Windows extended paths only"))],
    ids=["plain", "extended"],
)
def test_read_only_uri_uses_exact_reserved_filename_and_never_creates_or_writes(tmp_path, extended_path):
    path = tmp_path / "database # %253F \u96ea.sqlite3"
    with closing(sqlite3.connect(path)) as connection, connection:
        connection.execute("CREATE TABLE identity(value TEXT NOT NULL)")
        connection.execute("INSERT INTO identity VALUES('exact-authority')")
    selected = Path("\\\\?\\" + str(path)) if extended_path else path
    with closing(sqlite3.connect(sqlite_database.sqlite_file_uri(selected) + "?mode=ro", uri=True)) as connection:
        assert connection.execute("SELECT value FROM identity").fetchone() == ("exact-authority",)
        with pytest.raises(sqlite3.OperationalError, match="readonly"):
            connection.execute("CREATE TABLE forbidden_write(value INTEGER)")
    missing = path.with_name("missing # %253F \u96ea.sqlite3")
    selected_missing = Path("\\\\?\\" + str(missing)) if extended_path else missing
    with pytest.raises(sqlite3.OperationalError, match="unable to open"):
        sqlite3.connect(sqlite_database.sqlite_file_uri(selected_missing) + "?mode=ro", uri=True)
    assert not missing.exists()
    assert list(tmp_path.glob("*.sqlite3")) == [path]
