from __future__ import annotations

import json
import os
import shutil
import tempfile
import threading
from pathlib import Path
from typing import Any

from pydantic import ValidationError

from .contracts import (
    CHANNEL_ROLE_OPERATIONS,
    PROTOCOL_ONLY_OPERATIONS,
    ChannelConfig,
    ChannelsConfig,
    DebugConfig,
    RuntimeConfig,
)


class ConfigStoreError(RuntimeError):
    pass


class ConfigStore:
    def __init__(self, config_dir: str | Path | None = None, *, channels_default_available: bool = False) -> None:
        self.config_dir = Path(config_dir or Path(__file__).with_name("config")).resolve()
        self.channels_default_available = channels_default_available
        self._lock = threading.RLock()

    @property
    def channels_path(self) -> Path:
        return self.config_dir / "channels.json"

    def load_runtime(self) -> RuntimeConfig:
        return RuntimeConfig.model_validate(self._read_json(self.config_dir / "runtime.json"))

    def load_debug(self) -> DebugConfig:
        return DebugConfig.model_validate(self._read_json(self.config_dir / "debug.json"))

    def load_channels(self) -> ChannelsConfig:
        stored = self._load_stored_channels()
        if not self.channels_default_available:
            return stored
        # The ordinary application opts in; isolated repair runtimes retain the
        # original flag. Quarantine and missing local resources stay fail-closed.
        channels = []
        for channel in stored.channels:
            options = dict(channel.options)
            if (channel.models and options.get("configuration_state") == "missing_model"
                    and channel.adapter not in {"local_speech", "local_placeholder", "gpt_sovits_minimal"}):
                options.pop("configuration_state")
            channels.append(channel.model_copy(update={
                "enabled": bool(channel.models) and options.get("configuration_state") not in {"missing_model", "unavailable"},
                "options": options,
            }))
        return stored.model_copy(update={"channels": channels})

    def _load_stored_channels(self) -> ChannelsConfig:
        raw = self._read_json(self.channels_path)
        raw = self._reconcile_channel_roles(raw)
        return ChannelsConfig.model_validate(raw)

    def load_all(self) -> tuple[RuntimeConfig, DebugConfig, ChannelsConfig]:
        try:
            return self.load_runtime(), self.load_debug(), self.load_channels()
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise ConfigStoreError(f"invalid LLM core configuration: {exc}") from exc

    def add_channel(self, channel: ChannelConfig) -> ChannelsConfig:
        with self._lock:
            config = self._load_stored_channels()
            if any(item.channel_id == channel.channel_id for item in config.channels):
                raise ConfigStoreError(f"channel already exists: {channel.channel_id}")
            updated = config.model_copy(update={"channels": [*config.channels, channel]})
            self._write_model(self.channels_path, updated)
            return updated

    def update_channel(self, channel_id: str, channel: ChannelConfig) -> ChannelsConfig:
        with self._lock:
            config = self._load_stored_channels()
            if channel.channel_id != channel_id:
                raise ConfigStoreError("channel_id cannot be changed by update")
            found = False
            channels: list[ChannelConfig] = []
            for current in config.channels:
                if current.channel_id == channel_id:
                    channels.append(channel)
                    found = True
                else:
                    channels.append(current)
            if not found:
                raise ConfigStoreError(f"channel not found: {channel_id}")
            updated = config.model_copy(update={"channels": channels})
            self._write_model(self.channels_path, updated)
            return updated

    def delete_channel(self, channel_id: str) -> ChannelsConfig:
        with self._lock:
            config = self._load_stored_channels()
            channels = [item for item in config.channels if item.channel_id != channel_id]
            if len(channels) == len(config.channels):
                raise ConfigStoreError(f"channel not found: {channel_id}")
            updated = config.model_copy(update={"channels": channels})
            self._write_model(self.channels_path, updated)
            return updated

    def enable_channels(self, channel_ids: set[str]) -> ChannelsConfig:
        """Enable a validated group of channels with one atomic file replace."""
        with self._lock:
            config = self._load_stored_channels()
            requested = {str(channel_id) for channel_id in channel_ids if channel_id}
            existing = {channel.channel_id for channel in config.channels}
            missing = requested - existing
            if missing:
                raise ConfigStoreError(
                    "channel not found: " + ", ".join(sorted(missing))
                )
            if not requested:
                return config
            channels = [
                channel.model_copy(update={"enabled": True})
                if channel.channel_id in requested and not channel.enabled
                else channel
                for channel in config.channels
            ]
            updated = ChannelsConfig.model_validate(
                config.model_copy(update={"channels": channels}).model_dump(mode="json")
            )
            self._write_model(self.channels_path, updated)
            return updated

    def replace_channels(self, config: ChannelsConfig) -> ChannelsConfig:
        """Replace the channel catalog, primarily for transactional rollback."""
        with self._lock:
            validated = ChannelsConfig.model_validate(config.model_dump(mode="json"))
            self._write_model(self.channels_path, validated)
            return validated

    def create_channel_from_template(
        self,
        provider_id: str,
        channel_id: str,
        *,
        provider_root: str | Path | None = None,
        channel_role: str = "chat",
    ) -> ChannelConfig:
        root = Path(provider_root or Path(__file__).with_name("remote_call") / "providers")
        template_path = root / provider_id / "channel_template.json"
        data = self._read_json(template_path)
        data["channel_id"] = channel_id
        data["enabled"] = False
        data["api_key"] = ""
        data["channel_role"] = channel_role
        data.pop("credential_ref", None)
        role_defaults = data.pop("role_defaults", None)
        if isinstance(role_defaults, dict) and channel_role in role_defaults:
            role_default = role_defaults[channel_role] or {}
            if isinstance(role_default, dict):
                role_default = dict(role_default)
                role_base_url = role_default.pop("base_url", None)
                if role_base_url:
                    data["base_url"] = role_base_url
            else:
                role_default = {}
            defaults = dict(data.get("options") or {})
            defaults.update(role_default)
            data["options"] = defaults
        data.pop("supported_roles", None)
        channel = ChannelConfig.model_validate(data)
        self.add_channel(channel)
        return channel

    def _reconcile_channel_roles(self, raw: dict[str, Any]) -> dict[str, Any]:
        """Migrate legacy channels that predate per-role channels.

        Channels without an explicit ``channel_role`` are assigned the role of
        their model operations. Channels that mix multiple roles are split into
        one channel per role so each model type owns its own channel pool.
        """

        channels = raw.get("channels")
        if not isinstance(channels, list):
            return raw
        migrated: list[dict[str, Any]] = []
        changed = False
        for item in channels:
            if not isinstance(item, dict):
                migrated.append(item)
                continue
            if isinstance(item.get("channel_role"), str):
                migrated.append(item)
                continue
            changed = True
            role_names = self._channel_roles_from_operations(item)
            if not role_names:
                role_names = ["chat"]
            if len(role_names) == 1:
                copy = dict(item)
                copy["channel_role"] = role_names[0]
                migrated.append(copy)
                continue
            base_id = str(item.get("channel_id") or "channel")
            for role in role_names:
                copy = dict(item)
                if base_id == "local_placeholder":
                    copy["channel_id"] = "local_stt" if role == "stt" else "local_tts"
                else:
                    copy["channel_id"] = f"{base_id}_{role}"
                copy["channel_role"] = role
                role_ops = {CHANNEL_ROLE_OPERATIONS[role].value}
                protocol_ops = {
                    operation.value for operation in PROTOCOL_ONLY_OPERATIONS
                }
                kept_models: list[dict[str, Any]] = []
                for model in item.get("models", []):
                    if not isinstance(model, dict):
                        continue
                    operations = set(model.get("operations", []))
                    if CHANNEL_ROLE_OPERATIONS[role].value not in operations:
                        continue
                    model_copy = dict(model)
                    model_copy["operations"] = sorted(
                        (operations & protocol_ops) | role_ops
                    )
                    kept_models.append(model_copy)
                copy["models"] = kept_models
                migrated.append(copy)
        if not changed:
            return raw
        raw["channels"] = migrated
        self._write_raw_json(self.channels_path, raw)
        return raw

    @staticmethod
    def _channel_roles_from_operations(item: dict[str, Any]) -> list[str]:
        operations = {
            operation
            for model in item.get("models", [])
            if isinstance(model, dict)
            for operation in model.get("operations", [])
        }
        roles = [
            role
            for role, operation in CHANNEL_ROLE_OPERATIONS.items()
            if operation.value in operations
        ]
        return sorted(roles)

    def _write_raw_json(self, path: Path, value: dict[str, Any]) -> None:
        payload = json.dumps(value, ensure_ascii=False, indent=2) + "\n"
        temp_name: str | None = None
        try:
            with tempfile.NamedTemporaryFile(
                "w",
                encoding="utf-8",
                dir=path.parent,
                prefix=f".{path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temp_name = handle.name
                handle.write(payload)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temp_name, path)
        except OSError as exc:
            if temp_name:
                Path(temp_name).unlink(missing_ok=True)
            raise ConfigStoreError(f"failed to save {path}: {exc}") from exc

    def load_channel_templates(
        self,
        *,
        provider_root: str | Path | None = None,
    ) -> list[ChannelConfig]:
        root = Path(provider_root or Path(__file__).with_name("remote_call") / "providers")
        try:
            provider_directories = sorted(
                path
                for path in root.iterdir()
                if path.is_dir() and not path.name.startswith("_")
            )
            templates = [
                ChannelConfig.model_validate(
                    self._read_json(path / "channel_template.json")
                )
                for path in provider_directories
                if (path / "channel_template.json").is_file()
            ]
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise ConfigStoreError(f"invalid channel template: {exc}") from exc
        return templates

    def _read_json(self, path: Path) -> dict[str, Any]:
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)

    def _write_model(self, path: Path, model: Any) -> None:
        if isinstance(model, ChannelsConfig):
            try:
                model = ChannelsConfig.model_validate(model.model_dump(mode="json"))
            except ValidationError as exc:
                raise ConfigStoreError(
                    f"refusing to persist invalid channel configuration: {exc}"
                ) from exc
        path.parent.mkdir(parents=True, exist_ok=True)
        payload = json.dumps(model.model_dump(mode="json"), ensure_ascii=False, indent=2) + "\n"
        temp_name: str | None = None
        try:
            with tempfile.NamedTemporaryFile(
                "w",
                encoding="utf-8",
                dir=path.parent,
                prefix=f".{path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temp_name = handle.name
                handle.write(payload)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temp_name, path)
        except OSError as exc:
            if temp_name:
                Path(temp_name).unlink(missing_ok=True)
            raise ConfigStoreError(f"failed to save {path}: {exc}") from exc

    def copy_template_directory(
        self,
        provider_id: str,
        destination: str | Path,
        *,
        provider_root: str | Path | None = None,
    ) -> Path:
        root = Path(provider_root or Path(__file__).with_name("remote_call") / "providers")
        source = root / provider_id
        target = Path(destination)
        if target.exists():
            raise ConfigStoreError(f"destination already exists: {target}")
        shutil.copytree(
            source,
            target,
            ignore=shutil.ignore_patterns("__pycache__", "*.pyc"),
        )
        return target
