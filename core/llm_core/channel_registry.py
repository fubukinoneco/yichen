"""Beichen channel configuration authority, independent of either runtime."""

from __future__ import annotations

import hashlib
import hmac
import json
import os
import re
import time
from pathlib import Path

from pydantic import ValidationError

from core.shared.model_connection_test import ModelConnectionTester

from .config_store import ConfigStore
from .contracts import CHANNEL_ROLE_OPERATIONS, IDENTIFIER_PATTERN, ChannelConfig, ChannelsConfig, RuntimeConfig


CHANNEL_OPERATIONS = frozenset({"beichen.channels.snapshot", "beichen.channels.apply", "beichen.channels.test"})
_ROLE_TO_INTERNAL = {"text_to_speech": "tts", "speech_to_text": "stt"}
_ROLE_TO_PUBLIC = {value: key for key, value in _ROLE_TO_INTERNAL.items()}
_REMOTE_ROLE_ADAPTERS = {
    "chat": frozenset({"openai", "qwen", "glm", "ollama", "deepseek", "volcengine"}),
    "vision": frozenset({"openai", "qwen", "volcengine"}),
    "embedding": frozenset({"openai", "qwen", "glm"}),
    "rerank": frozenset({"glm"}),
    "tts": frozenset({"openai", "qwen", "glm", "volcengine"}),
    "stt": frozenset({"openai", "qwen", "glm", "volcengine"}),
    "image_generation": frozenset({"openai", "glm"}),
    "video_generation": frozenset({"glm"}),
}
_PROTECTED_ADAPTERS = frozenset({"local_placeholder", "local_speech", "gpt_sovits_minimal", "llama_cpp"})
_CHANNEL_FIELDS = frozenset({
    "channel_id", "provider_id", "adapter", "channel_role", "enabled", "base_url",
    "auth_kind", "native_web_search_enabled", "max_concurrent", "headers", "models", "options", "system_managed",
})
_SHA256 = re.compile(r"^[0-9a-f]{64}$")


class ChannelRegistryError(RuntimeError):
    def __init__(self, code: str):
        self.code = "beichen.channels." + code
        super().__init__(self.code)


def canonical_sha256(value: object) -> str:
    return hashlib.sha256(json.dumps(
        value, ensure_ascii=False, sort_keys=True, separators=(",", ":"), allow_nan=False,
    ).encode("utf-8")).hexdigest()


def channel_credential(channel: ChannelConfig) -> str:
    if channel.auth_kind == "none":
        return ""
    if channel.api_key:
        return channel.api_key
    return os.environ.get(channel.credential_ref.removeprefix("env:"), "") if channel.credential_ref else ""


def supports_registered_channel_role(adapter: str, role: str) -> bool:
    # Local visibility does not grant the remote-only put_channel permission.
    if adapter == "llama_cpp":
        return role == "chat"
    return adapter in _REMOTE_ROLE_ADAPTERS.get(role, ())


def system_managed_channel(channel_id: str, adapter: str) -> bool:
    return channel_id.startswith("managed-ocr-") or adapter in _PROTECTED_ADAPTERS


def credential_ref(channel_id: str) -> str:
    digest = hashlib.sha256(channel_id.encode("utf-8")).hexdigest()[:32]
    return "credential.workbench.channel." + digest


def credential_projection(config: ChannelsConfig, channel: ChannelConfig) -> dict | None:
    if channel.auth_kind == "none":
        return None
    secret = channel_credential(channel)
    return {
        "credential_ref": credential_ref(channel.channel_id),
        "credential_present": bool(secret),
        "masked_tail": secret[-4:] if len(secret) > 4 else None,
        "generation": ConfigStore.credential_generation(config, channel.channel_id),
    }


def public_channel(config: ChannelsConfig, channel: ChannelConfig) -> dict:
    row = channel.model_dump(mode="json", exclude={"api_key", "credential_ref", "activation_explicit"})
    row["channel_role"] = _ROLE_TO_PUBLIC.get(channel.channel_role, channel.channel_role)
    row["system_managed"] = system_managed_channel(channel.channel_id, channel.adapter)
    for model in row["models"]:
        model["operations"] = sorted(model["operations"])
        model["capabilities"] = sorted(model["capabilities"])
    credential = credential_projection(config, channel)
    reason = (
        "credential-missing" if credential is not None and not credential["credential_present"]
        else "channel-unavailable" if not channel.enabled else None
    )
    return {"channel": row, "credential": credential, "routable": reason is None, "unavailable_reason": reason}


def channel_safety_projection(config: ChannelsConfig) -> dict:
    """Non-secret revocation facts; parameters and display-only changes do not revoke."""
    grants = {}
    for channel in ConfigStore.available_channels(config).channels:
        if not channel.enabled or (channel.auth_kind == "bearer" and not channel_credential(channel)):
            continue
        grants[channel.channel_id] = canonical_sha256({
            "provider": channel.provider_id, "adapter": channel.adapter, "role": channel.channel_role,
            "endpoint": channel.base_url, "auth": channel.auth_kind,
            "credential_generation": ConfigStore.credential_generation(config, channel.channel_id),
            "registration_generation": config.channel_generations.get(channel.channel_id, 0),
            "maximum_concurrency": channel.max_concurrent,
            "native_web_search": channel.native_web_search_enabled,
            "models": sorted(({
                "id": model.model_id, "selector": model.provider_model,
                "operations": sorted(model.operations), "capabilities": sorted(model.capabilities),
            } for model in channel.models), key=lambda model: model["id"]),
        })
    return {"catalog_revision": config.catalog_revision, "channel_grants": grants}


def _command_key(value: object) -> str:
    if not isinstance(value, str) or not 1 <= len(value) <= 200 or value != value.strip() or any(
        ord(char) < 32 or 127 <= ord(char) <= 159 for char in value
    ):
        raise ChannelRegistryError("request_invalid")
    return canonical_sha256(value)


def _identifier(value: object) -> str:
    if not isinstance(value, str) or not 1 <= len(value) <= 128 or re.fullmatch(IDENTIFIER_PATTERN, value) is None:
        raise ChannelRegistryError("request_invalid")
    return value


def _nonnegative(value: object) -> int:
    if type(value) is not int or value < 0:
        raise ChannelRegistryError("request_invalid")
    return value


def _receipt_valid(receipt: object, revision: int) -> bool:
    if not isinstance(receipt, dict) or type(receipt.get("catalog_revision")) is not int:
        return False
    unsigned = {key: value for key, value in receipt.items() if key != "receipt_sha256"}
    return (
        receipt["catalog_revision"] <= revision
        and receipt.get("receipt_sha256") == canonical_sha256(unsigned)
    )


class ChannelRegistry:
    def __init__(self, root: Path | ConfigStore, *, allow_management: bool = True, ocr_channels=None,
                 channel_permit_root: Path | None = None) -> None:
        self.store = root if isinstance(root, ConfigStore) else ConfigStore(
            root, channels_default_available=True, channel_permit_root=channel_permit_root,
        )
        self.allow_management = allow_management
        self._probe = ModelConnectionTester()
        self._ocr_channels = ocr_channels or (lambda: ())

    def initialize(self) -> ChannelsConfig:
        return self.store.initialize_channels()

    def safety_projection(self) -> dict:
        return channel_safety_projection(self.store.load_registered_channels())

    def snapshot(self, config: ChannelsConfig | None = None) -> dict:
        if config is None:
            config = self.store.load_registered_channels()
        channels = [public_channel(config, channel) for channel in self.store.available_channels(config).channels]
        channels.extend(self._ocr_channels())
        channels.sort(key=lambda item: item["channel"]["channel_id"])
        return {
            "schema_version": "2.0", "catalog_revision": config.catalog_revision, "channels": channels,
            "catalog_sha256": canonical_sha256(channels),
        }

    def dispatch(self, operation: str, payload: dict) -> dict:
        if operation == "beichen.channels.snapshot" and not payload:
            return self.snapshot()
        if not self.allow_management:
            raise ChannelRegistryError("management_unavailable")
        if operation == "beichen.channels.apply":
            return self.apply(payload)
        if operation == "beichen.channels.test":
            from .model_connection_test import prepare_registered_connection_test

            return self._probe.run(payload, lambda channel_id, model_id: prepare_registered_connection_test(
                self.store, RuntimeConfig(), channel_id, model_id,
                credential_ready=lambda channel: bool(channel_credential(channel)) or channel.auth_kind == "none",
            ))
        raise ChannelRegistryError("request_invalid")

    def apply(self, payload: dict) -> dict:
        if not isinstance(payload, dict) or set(payload) - {"expected_revision", "mutation", "caller_idempotency_key"}:
            raise ChannelRegistryError("request_invalid")
        expected = _nonnegative(payload.get("expected_revision"))
        mutation = payload.get("mutation")
        if expected == 0 or not isinstance(mutation, dict):
            raise ChannelRegistryError("request_invalid")
        command_key = _command_key(payload["caller_idempotency_key"]) if "caller_idempotency_key" in payload else None
        kind = mutation.get("mutation_kind")
        if not isinstance(kind, str):
            raise ChannelRegistryError("request_invalid")
        channel_id, incoming, action, value, expected_generation = self._intent(kind, mutation)
        scrubbed = {key: val for key, val in mutation.items() if key != "credential_value"}
        request_sha = canonical_sha256({"expected_revision": expected, "mutation": scrubbed})
        with self.store.channel_transaction():
            current = self.store.load_registered_channels()
            previous = next((row for row in current.channels if row.channel_id == channel_id), None)
            generation = self.store.credential_generation(current, channel_id)
            receipts = dict(current.management_receipts)
            if command_key is not None and (receipt := receipts.get(command_key)) is not None:
                if (not _receipt_valid(receipt, current.catalog_revision)
                        or receipt["request_sha256"] != request_sha
                        or (action == "set" and (
                            previous is None or receipt["credential_generation"] != generation
                            or not hmac.compare_digest(previous.api_key.encode("utf-8"), value.encode("utf-8"))
                        ))):
                    raise ChannelRegistryError("idempotency_conflict")
                return self._response(current, receipt, "replayed")
            if expected != current.catalog_revision:
                raise ChannelRegistryError("revision_conflict")
            if expected_generation is not None and expected_generation != generation:
                raise ChannelRegistryError("credential_conflict")
            if system_managed_channel(channel_id, previous.adapter if previous is not None else ""):
                raise ChannelRegistryError("system_channel_read_only")
            changed_row = self._change(kind, previous, incoming, action, value, mutation)
            channels = [row for row in current.channels if row.channel_id != channel_id]
            if changed_row is not None:
                channels.append(changed_row)
            channels.sort(key=lambda row: row.channel_id)
            if sorted(current.channels, key=lambda row: row.channel_id) == channels:
                channels = current.channels
            if len(channels) > 256:
                raise ChannelRegistryError("catalog_limit")
            updated = self.store.next_channels(current, channels)
            snapshot = self.snapshot(updated)
            changed = updated is not current
            receipt = {
                "schema_version": "1.0", "command_ref": "provider-catalog-command:" + (command_key or request_sha),
                "request_sha256": request_sha, "applied_at_unix_ms": time.time_ns() // 1_000_000,
                "mutation_kind": kind, "channel_id": channel_id, "expected_revision": expected,
                "previous_revision": current.catalog_revision, "catalog_revision": updated.catalog_revision,
                "catalog_sha256": snapshot["catalog_sha256"],
                "credential_generation": self.store.credential_generation(updated, channel_id),
                "changed": changed,
            }
            receipt["receipt_sha256"] = canonical_sha256(receipt)
            if command_key is not None:
                receipts[command_key] = receipt
                if len(receipts) > 128:
                    oldest = min(
                        (key for key in receipts if key != command_key),
                        key=lambda key: (receipts[key].get("applied_at_unix_ms", 0), key),
                    )
                    del receipts[oldest]
                updated = updated.model_copy(update={"management_receipts": receipts})
            if changed or command_key is not None:
                self.store.write_channel_transaction(updated)
            return self._response(updated, receipt, "applied" if changed else "no-change", snapshot=snapshot)

    @staticmethod
    def _intent(kind: str, mutation: dict):
        fields = {
            "put_channel": {"channel", "credential_action", "credential_value", "expected_credential_generation"},
            "set_enabled": {"channel_id", "enabled"},
            "remove_channel": {"channel_id"},
            "set_credential": {"channel_id", "expected_credential_generation", "credential_value"},
            "clear_credential": {"channel_id", "expected_credential_generation"},
        }
        if kind not in fields or set(mutation) - fields[kind] - {"mutation_kind"}:
            raise ChannelRegistryError("request_invalid")
        incoming = mutation.get("channel")
        if kind == "put_channel":
            if not isinstance(incoming, dict) or set(incoming) - _CHANNEL_FIELDS:
                raise ChannelRegistryError("request_invalid")
            channel_id = _identifier(incoming.get("channel_id"))
            action = mutation.get("credential_action", "keep")
        else:
            channel_id = _identifier(mutation.get("channel_id"))
            action = {"set_credential": "set", "clear_credential": "clear"}.get(kind, "keep")
        expected = mutation.get("expected_credential_generation")
        value = mutation.get("credential_value")
        if action == "keep":
            if expected is not None or value is not None:
                raise ChannelRegistryError("request_invalid")
        elif action in ("set", "clear"):
            expected = _nonnegative(expected)
            if action == "set" and (
                not isinstance(value, str) or not 1 <= len(value) <= 8192 or any(char.isspace() for char in value)
            ):
                raise ChannelRegistryError("credential_invalid")
            if action == "clear" and value is not None:
                raise ChannelRegistryError("request_invalid")
        else:
            raise ChannelRegistryError("request_invalid")
        return channel_id, incoming, action, value, expected

    @staticmethod
    def _change(kind, previous, incoming, action, value, mutation):
        if kind != "put_channel" and previous is None:
            raise ChannelRegistryError("channel_not_found")
        if kind == "remove_channel":
            return None
        if kind == "put_channel":
            if incoming.get("system_managed", False):
                raise ChannelRegistryError("system_channel_read_only")
            row = {key: value for key, value in incoming.items() if key != "system_managed"}
            role = row.get("channel_role", "chat")
            if not isinstance(role, str):
                raise ChannelRegistryError("request_invalid")
            row["channel_role"] = _ROLE_TO_INTERNAL.get(role, role)
            if type(row.get("enabled", False)) is not bool or type(row.get("max_concurrent", 1)) is not int:
                raise ChannelRegistryError("request_invalid")
            row["activation_explicit"] = previous is not None and previous.activation_explicit
            if row["activation_explicit"]:
                row["enabled"] = previous.enabled
        else:
            row = previous.model_dump(mode="json")
        if kind == "set_enabled":
            if type(mutation.get("enabled")) is not bool:
                raise ChannelRegistryError("request_invalid")
            row.update({"enabled": mutation["enabled"], "activation_explicit": True})
        if action in ("set", "clear") and row.get("auth_kind") != "bearer":
            raise ChannelRegistryError("credential_not_supported")
        if action == "set":
            row.update({"api_key": value, "credential_ref": ""})
        elif action == "clear":
            row.update({"api_key": "", "credential_ref": ""})
        elif previous is not None and row.get("auth_kind") == "bearer":
            row.update({"api_key": previous.api_key, "credential_ref": previous.credential_ref})
        try:
            channel = ChannelConfig.model_validate(row)
        except ValidationError:
            raise ChannelRegistryError("channel_invalid") from None
        if kind == "put_channel":
            supported = _REMOTE_ROLE_ADAPTERS.get(channel.channel_role, ())
            operation = CHANNEL_ROLE_OPERATIONS.get(channel.channel_role)
            if (channel.adapter not in supported or not channel.base_url
                    or any(operation not in model.operations for model in channel.models)):
                raise ChannelRegistryError("channel_operation_unsupported")
        return channel

    def _response(self, config, receipt, disposition, *, snapshot=None):
        snapshot = self.snapshot(config) if snapshot is None else snapshot
        return {
            "catalog": {"disposition": disposition, "snapshot": snapshot, "receipt": receipt},
            "runtime": {
                "state": "applied", "catalog_revision": snapshot["catalog_revision"],
                "catalog_sha256": snapshot["catalog_sha256"],
            },
        }
