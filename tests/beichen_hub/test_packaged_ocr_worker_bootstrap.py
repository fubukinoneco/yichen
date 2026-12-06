import os
from pathlib import Path
import sys

import pytest

from core import llm_core_ocr_worker_bootstrap as bootstrap


@pytest.mark.skipif(os.name != "nt", reason="only native Windows uses verbatim drive paths")
def test_windows_desktop_ocr_import_path_accepts_paddles_relative_dll_directory(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch,
) -> None:
    root = (tmp_path / "installed OCR runtime").resolve()
    packages = root / "python-runtime"
    paddle = packages / "paddle"
    (paddle / "base").mkdir(parents=True)
    (paddle / "libs").mkdir()
    monkeypatch.setattr(sys, "path", list(sys.path))
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(bootstrap.site, "USER_SITE", None)
    monkeypatch.setattr(bootstrap, "_frozen_arguments", None)

    assert bootstrap.prepare_frozen_worker_runtime(["--ocr-runtime-root", "\\\\?\\" + str(root)])
    assert bootstrap.site.USER_SITE == sys.path[0] == str(packages)
    with os.add_dll_directory(sys.path[0] + r"\paddle\base\..\libs"):
        pass
