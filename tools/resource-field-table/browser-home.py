"""Prepare Chromium's known folders in this test's managed home only."""

import ctypes
import sys
from pathlib import Path

home = Path(sys.argv[1]).resolve(strict=True)
if (home.name, home.parent.name, home.parent.parent.parent.name) != ("home", "browser-check", ".work"):
    raise RuntimeError("Expected an isolated browser verification home")

shell = ctypes.windll.shell32
for folder in (26, 28):  # roaming and local AppData
    buf = ctypes.create_unicode_buffer(32768)
    if shell.SHGetFolderPathW(None, folder | 0x4000, None, 0, buf) != 0:
        raise RuntimeError("Windows did not resolve the test profile folder")
    target = Path(buf.value).resolve()
    if not target.is_relative_to(home):
        raise RuntimeError("Windows did not bind AppData to this test profile")
    target.mkdir(parents=True, exist_ok=True)
    if shell.SHGetFolderPathW(None, folder, None, 0, buf) != 0:
        raise RuntimeError("Windows did not confirm the test profile folder")
