"""Compatibility import for the local OCR worker."""

import sys
from core.llm_core.ocr import worker

if __name__ == "__main__":
    raise SystemExit(worker.main())
sys.modules[__name__] = worker
