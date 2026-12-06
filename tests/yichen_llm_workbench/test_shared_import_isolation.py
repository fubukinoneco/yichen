"""Shared channel/audio imports must not eagerly load either harness."""
import subprocess
import sys
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


def test_shared_channel_audio_imports_do_not_load_harness_runtime():
    code = """
import sys
import core.llm_core.channel_registry
import core.llm_core.channel_permit
import core.llm_core.search_channels
import core.llm_core.ocr.registry
import core.yichen_llm_workbench.voice_provider
assert 'core.llm_core.runtime' not in sys.modules
assert 'core.llm_core.connectivity_test' not in sys.modules
assert 'core.llm_core.remote_call.registry' not in sys.modules
assert not any(name.startswith('core.beichen_hub') for name in sys.modules)
"""
    result = subprocess.run([sys.executable, "-B", "-c", code], cwd=ROOT, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stderr


def test_existing_public_exports_remain_resolvable_on_demand():
    code = """
import core.llm_core as shared
from core.llm_core.runtime import LLMCoreRuntime
assert shared.LLMCoreRuntime is LLMCoreRuntime
from core.llm_core.remote_call import ProviderRegistry
from core.llm_core.remote_call.registry import ProviderRegistry as DirectRegistry
assert ProviderRegistry is DirectRegistry
try:
    shared.no_such_export
except AttributeError:
    pass
else:
    raise AssertionError('missing export did not fail')
"""
    result = subprocess.run([sys.executable, "-B", "-c", code], cwd=ROOT, capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stderr
