"""Synthetic original-M01 receipts consumed by the opt-in formal owner gate."""
from __future__ import annotations

import json
import sys
from datetime import datetime, timezone
from pathlib import Path

from core.beichen_hub.information_control import InformationDirection, RuntimeCorrelation, build_final_inbound
from core.beichen_hub.information_control.service import InformationControlService
from core.beichen_hub.xingshi_migration.target import prepare_migration_history
from tests.beichen_hub.test_experience_journal_lifecycle import _service
from tests.beichen_hub.test_information_control_repository import _information, _projections
from tests.beichen_hub.test_xingshi_migration_target_owner import _history


def capture(root: Path) -> dict:
    source, target = _service(root / "source"), _service(root / "target")
    source.start()
    target.start()
    now = datetime(2026, 10, 7, tzinfo=timezone.utc)
    operation = "a" * 64
    identity, governance = _projections()
    def ordinary(name: str):
        final = build_final_inbound(_information(information_id=name, idempotency_key=name,
            direction=InformationDirection.INBOUND, text=name), received_at=now, experience_order=1,
            standardized_at=now, identity=identity, governance=governance, source_revision="synthetic-v1",
            runtime=RuntimeCorrelation(run_id=f"live-{name}"))
        return target.append(InformationControlService._append_request(final))
    try:
        prepared = prepare_migration_history(operation_id=operation, package_id="c" * 64,
            workspace_id="synthetic-target", source_items=_history(source), prepared_at=now)
        ordinary("old-target-memory")
        arguments = dict(operation_id=operation, candidate_sha256="b" * 64, source_count=2,
            check_authority=lambda: None)
        target.migration_append_page(**arguments, sources=prepared.sources[:1], completion=None)
        ordinary("ordinary-during-import")
        receipt = target.migration_append_page(**arguments, sources=prepared.sources[1:], completion=prepared.completion)
        ordinary("ordinary-after-cutover")
        return {"items": [item.model_dump(mode="json") for item in target.page(limit=10).items],
            "bindings": [item.source_binding for item in prepared.sources],
            "imported_history_sha256": prepared.imported_history_sha256,
            "actual_m01_completion_receipt": receipt["completion_receipt"]}
    finally:
        source.stop()
        target.stop()


if __name__ == "__main__":
    print(json.dumps(capture(Path(sys.argv[1])), ensure_ascii=True, separators=(",", ":")))
