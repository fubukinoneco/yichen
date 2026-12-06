from __future__ import annotations

from typing import Any

from ..contracts import canonical_json_hash
from ..sidecar_protocol import SIDECAR_MAX_RESULT_BYTES, SidecarHostGatewayError
from .target_paging import target_owner_page

TARGET_OPERATION = "beichen.xingshi.migration.target"
TARGET_CHECK_OPERATION = "xingshi.migration.target.check"


class NativeMigrationTarget:
    """Historical receipts and safe cleanup only; automatic import is retired."""

    def close(self) -> None:
        return

    def handle(self, *, application: Any, gateway: Any, request_id: str, payload: dict,
               max_output_bytes: int = SIDECAR_MAX_RESULT_BYTES - 4096, persona_owner: Any = None) -> dict:
        if set(payload) != {"proof", "action", "arguments"} or not isinstance(payload["arguments"], dict):
            raise ValueError("invalid native target request")
        proof, action, args = payload["proof"], payload["action"], payload["arguments"]
        if not isinstance(proof, dict) or set(proof) != {"operation_id", "run_id", "captured_scope_sha256", "request_sha256"}:
            raise ValueError("invalid native target proof")
        if proof["request_sha256"] != canonical_json_hash({"action": action, "arguments": args}):
            raise ValueError("changed native target request")
        if action not in {"receipt", "read_page", "read_fragment", "persona_readback", "discard_preparation"}:
            raise SidecarHostGatewayError("xingshi.migration.automatic_import_retired")
        result = gateway.request(parent_request_id=request_id, operation=TARGET_CHECK_OPERATION, payload=proof, timeout_seconds=1.0)
        if result.get("allowed") is not True:
            raise SidecarHostGatewayError("xingshi.migration.scope_changed")
        journal = application.experience_journal
        if action == "receipt":
            return {"receipt": journal.migration_receipt(operation_id=proof["operation_id"], candidate_sha256=args["candidate_sha256"])}
        if action == "read_page":
            return target_owner_page(journal, cursor=args["cursor"], max_output_bytes=max_output_bytes)
        if action == "read_fragment":
            return {"schema_version": 1, "source": "m01_experience_journal",
                    "fragment": journal.read_payload_fragment(**args).model_dump(mode="json")}
        if action == "persona_readback":
            if persona_owner is None:
                raise SidecarHostGatewayError("xingshi.migration.persona_owner_unavailable")
            receipt = persona_owner.read_migration_static_receipt(**args)
            result = gateway.request(parent_request_id=request_id, operation=TARGET_CHECK_OPERATION, payload=proof, timeout_seconds=1.0)
            if result.get("allowed") is not True:
                raise SidecarHostGatewayError("xingshi.migration.scope_changed")
            return receipt
        if args:
            raise ValueError("invalid target preparation discard")
        return {"discarded_preparation": True, "automatic_import_retired": True}
