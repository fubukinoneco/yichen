"""Real journal/sidecar endpoint for the Rust formal adapter contract test."""
from __future__ import annotations

import json
from pathlib import Path
import sys
from types import SimpleNamespace

from core.beichen_hub.experience_journal import (
    ExperienceAppendRequest, ExperienceContent, ExperienceEntryEnvelope,
    ExperienceJournalConfig, ExperienceJournalService,
)
from core.beichen_hub.sidecar_application import SidecarApplicationRuntime


class Response:
    def complete(self, value):
        print(json.dumps(value, ensure_ascii=True))

    def fail(self, code, **kwargs):
        raise RuntimeError(code)


def main() -> None:
    mode, directory = sys.argv[1:]
    service = ExperienceJournalService(config=ExperienceJournalConfig(data_directory=str(Path(directory))))
    service.start()
    try:
        if mode == "prepare":
            service.append(ExperienceAppendRequest(
                producer_id="tests.formal_fragment_bridge", idempotency_key="large-wire",
                envelope=ExperienceEntryEnvelope(kind="perception.message",
                    content=ExperienceContent(inline_snapshot={"text": "memory" * 50000})),
            ))
            Response().complete({"schema_version": 1, "source": "m01_experience_journal",
                                 "page": service.source_page(limit=10).model_dump(mode="json")})
        else:
            runtime = object.__new__(SidecarApplicationRuntime)
            runtime.application = SimpleNamespace(experience_journal=service)
            runtime._handle_xingshi_formal_memory_source_read(
                SimpleNamespace(payload=json.load(sys.stdin)), Response())
    finally:
        service.stop()


if __name__ == "__main__":
    main()
