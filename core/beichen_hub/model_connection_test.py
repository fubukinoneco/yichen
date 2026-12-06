"""Compatibility import for the Beichen desktop connection test."""

import sys
from core.llm_core import model_connection_test

sys.modules[__name__] = model_connection_test
