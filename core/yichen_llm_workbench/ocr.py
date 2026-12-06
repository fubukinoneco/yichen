"""Compatibility import for the public Workbench OCR protocol."""

import sys
from core.llm_core.ocr import registry

sys.modules[__name__] = registry
