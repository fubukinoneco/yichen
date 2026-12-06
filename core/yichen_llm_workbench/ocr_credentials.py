"""Compatibility import for the local OCR credential implementation."""

import sys
from core.llm_core.ocr import credentials

sys.modules[__name__] = credentials
