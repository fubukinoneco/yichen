"""Keep the OCR child on its own locked wheels before PyInstaller's hooks."""

import sys


if sys.argv[1:2] == ["--ocr-worker"]:
    from core.llm_core_ocr_worker_bootstrap import prepare_frozen_worker_runtime

    if not prepare_frozen_worker_runtime(sys.argv[2:]):
        raise SystemExit(2)
