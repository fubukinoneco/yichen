"""Synthetic Rust ingress proof through the real Python notice handler."""

from __future__ import annotations

import json
import sys
from pathlib import Path
from unittest.mock import patch

from core.llm_core.llm_manager import LLMManager
from tests.conftest import TestPlaceholderAdapter

from tests.beichen_hub.test_xingshi_notice_scope import (
    accept_native_scope_bridge_notices, native_scope_bridge_notices,
)


def main() -> None:
    request = json.load(sys.stdin)
    if sys.argv[1] == "prepare":
        result = native_scope_bridge_notices(request["owner_id"], request["workspace_id"])
    elif sys.argv[1] == "accept":
        production_factory = LLMManager._create_adapter

        def create_adapter(manager, channel):
            if channel.adapter == "test_placeholder":
                return TestPlaceholderAdapter(channel, manager.runtime_config, manager.artifacts)
            return production_factory(manager, channel)

        # Standalone Python has no pytest autouse fixtures. Install the same
        # test-only provider as tests.conftest; the handler still forbids calls.
        with patch.object(LLMManager, "_create_adapter", create_adapter):
            result = accept_native_scope_bridge_notices(Path(sys.argv[2]), request)
    else:
        raise ValueError("unknown fixture mode")
    print(json.dumps(result))


if __name__ == "__main__":
    main()
