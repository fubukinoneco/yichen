from __future__ import annotations

import json
import os
import shutil
import tempfile
import threading
from contextlib import contextmanager, nullcontext
from pathlib import Path
from typing import Any

from pydantic import ValidationError

from .channel_permit import ChannelPermitUnavailable, catalog_write_permit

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
    def __init__(self, config_dir: str | Path | None = None, *, channels_default_available: bool = False,
                 channel_permit_root: Path | None = None) -> None:
        self.config_dir = Path(config_dir or Path(__file__).with_name("config")).resolve()
        self.channel_config_root = self.config_dir
        self.channel_permit_root = self.config_dir if channel_permit_root is None else channel_permit_root.resolve()
        self.channels_default_available = channels_default_available
        self._lock = threading.RLock()
        self._channel_mutations = None

    def bind_channel_mutations(self, owner) -> None:
        if self._channel_mutations is not None:
            raise ConfigStoreError("channel mutation authority is already installed")
        self._channel_mutations = owner

    def channel_mutation_scope(self):
        owner = self._channel_mutations
        return nullcontext() if owner is None else owner.mutation()

    def require_channel_publication(self) -> None:
        if self._channel_mutations is not None:
            self._channel_mutations.require_publication_confirmed()

    @property
    def channels_path(self) -> Path:
        return self.channel_config_root / "channels.json"

    def load_runtime(self) -> RuntimeConfig:
        return RuntimeConfig.model_validate(self._read_json(self.config_dir / "runtime.json"))

    def load_debug(self) -> DebugConfig:
        return DebugConfig.model_validate(self._read_json(self.config_dir / "debug.json"))

    def load_channels(self) -> ChannelsConfig:
        stored = self.load_registered_channels()
        if not self.channels_default_available:
            return stored
        return self.available_channels(stored)

    @staticmethod
    def available_channels(stored: ChannelsConfig) -> ChannelsConfig:
        # The ordinary application opts in; isolated repair runtimes retain the
        # original flag. Quarantine and missing local resources stay fail-closed.
        channels = []
        for channel in stored.channels:
            if channel.activation_explicit:
                channels.append(channel)
                continue
            options = dict(channel.options)
            if (channel.models and options.get("configuration_state") == "missing_model"
                    and channel.adapter not in {"local_speech", "local_placeholder", "gpt_sovits_minimal"}):
                options.pop("configuration_state")
            channels.append(channel.model_copy(update={
                "enabled": bool(channel.models) and options.get("configuration_state") not in {"missing_model", "unavailable"},
                "options": options,
            }))
        return stored.model_copy(update={"channels": channels})

    def load_registered_channels(self) -> ChannelsConfig:
        raw = self._read_json(self.channels_path)
        raw = self._reconcile_channel_roles(raw)
        return ChannelsConfig.model_validate(raw)

    @contextmanager
    def channel_transaction(self):
        """Share the same write lock with the standalone channel owner."""
        self.channel_config_root.mkdir(parents=True, exist_ok=True)
        try:
            with self.channel_mutation_scope(), self._lock, catalog_write_permit(self.channel_permit_root):
                yield
        except ChannelPermitUnavailable as error:
            raise ConfigStoreError("channel catalog is busy") from error

    def initialize_channels(self, *, seed: ChannelsConfig | None = None) -> ChannelsConfig:
        with self.channel_transaction():
            if self.channels_path.exists():
                return self.load_registered_channels()
            config = ChannelsConfig(channels=[]) if seed is None else seed
            self._write_model(self.channels_path, config)
            return config

    @staticmethod
    def credential_generation(config: ChannelsConfig, channel_id: str) -> int:
        if channel_id in config.credential_generations:
            return config.credential_generations[channel_id]
        channel = next((item for item in config.channels if item.channel_id == channel_id), None)
        return int(channel is not None and bool(channel.api_key or channel.credential_ref))

    @classmethod
    def next_channels(cls, current: ChannelsConfig, channels: list[ChannelConfig]) -> ChannelsConfig:
        if channels == current.channels:
            return current
        old = {item.channel_id: item for item in current.channels}
        new = {item.channel_id: item for item in channels}
        generations = dict(current.credential_generations)
        registrations = dict(current.channel_generations)
        authority = dict(current.channel_authority_generations)
        old_enabled = {item.channel_id for item in cls.available_channels(current).channels if item.enabled}
        new_enabled = {item.channel_id for item in cls.available_channels(
            current.model_copy(update={"channels": channels})).channels if item.enabled}
        for channel_id in old.keys() | new.keys():
            before, after = old.get(channel_id), new.get(channel_id)
            before_credential = ("", "") if before is None else (before.api_key, before.credential_ref)
            after_credential = ("", "") if after is None else (after.api_key, after.credential_ref)
            if before_credential != after_credential:
                generations[channel_id] = cls.credential_generation(current, channel_id) + 1
            transport_changed = (before is not None and after is not None and (
                before.headers != after.headers or before.options != after.options
            ))
            if ((before is None) != (after is None)
                    or (channel_id in old_enabled) != (channel_id in new_enabled) or transport_changed):
                registrations[channel_id] = registrations.get(channel_id, 0) + 1
            if ((before is None) != (after is None) or (
                before is not None and after is not None and (
                    (after.activation_explicit and not after.enabled and not (
                        before.activation_explicit and not before.enabled
                    )) or (before.auth_kind == after.auth_kind == "bearer"
                           and any(before_credential) and not any(after_credential))
                )
            )):
                authority[channel_id] = authority.get(channel_id, 0) + 1
        return current.model_copy(update={
            "channels": channels,
            "catalog_revision": current.catalog_revision + 1,
            "credential_generations": generations,
            "channel_generations": registrations,
            "channel_authority_generations": authority,
        })

    def write_channel_transaction(self, updated: ChannelsConfig) -> None:
        # The caller holds channel_transaction through read, CAS and replace.
        self._write_model(self.channels_path, updated)

    def load_all(self) -> tuple[RuntimeConfig, DebugConfig, ChannelsConfig]:
        try:
            return self.load_runtime(), self.load_debug(), self.load_channels()
        except (OSError, json.JSONDecodeError, ValidationError) as exc:
            raise ConfigStoreError(f"invalid LLM core configuration: {exc}") from exc

    def add_channel(self, channel: ChannelConfig, *, expected_revision: int | None = None) -> ChannelsConfig:
        with self.channel_transaction():
            config = self.load_registered_channels()
            if expected_revision is not None and config.catalog_revision != expected_revision:
                raise ConfigStoreError("channel catalog revision changed")
            if any(item.channel_id == channel.channel_id for item in config.channels):
                raise ConfigStoreError(f"channel already exists: {channel.channel_id}")
            updated = self.next_channels(config, [*config.channels, channel])
            self._write_model(self.channels_path, updated)
            return updated

    def update_channel(self, channel_id: str, channel: ChannelConfig, *, expected_revision: int | None = None) -> ChannelsConfig:
        with self.channel_transaction():
            config = self.load_registered_channels()
            if expected_revision is not None and config.catalog_revision != expected_revision:
                raise ConfigStoreError("channel catalog revision changed")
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
            updated = self.next_channels(config, channels)
            self._write_model(self.channels_path, updated)
            return updated

    def delete_channel(self, channel_id: str, *, expected_revision: int | None = None) -> ChannelsConfig:
        with self.channel_transaction():
            config = self.load_registered_channels()
            if expected_revision is not None and config.catalog_revision != expected_revision:
                raise ConfigStoreError("channel catalog revision changed")
            channels = [item for item in config.channels if item.channel_id != channel_id]
            if len(channels) == len(config.channels):
                raise ConfigStoreError(f"channel not found: {channel_id}")
            updated = self.next_channels(config, channels)
            self._write_model(self.channels_path, updated)
            return updated

    def enable_channels(self, channel_ids: set[str], *, expected_revision: int | None = None) -> ChannelsConfig:
        """Enable a validated group of channels with one atomic file replace."""
        with self.channel_transaction():
            config = self.load_registered_channels()
            if expected_revision is not None and config.catalog_revision != expected_revision:
                raise ConfigStoreError("channel catalog revision changed")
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
            updated = self.next_channels(config, channels)
            if updated is not config:
                self._write_model(self.channels_path, updated)
            return updated

    def replace_channels(
        self, config: ChannelsConfig, *, expected_revision: int | None = None,
        restore_management_receipts: bool = False,
    ) -> ChannelsConfig:
        """Replace the channel catalog, primarily for transactional rollback."""
        with self.channel_transaction():
            try:
                current = self.load_registered_channels()
            except FileNotFoundError:
                current = ChannelsConfig(channels=[])
            if expected_revision is not None and current.catalog_revision != expected_revision:
                raise ConfigStoreError("channel catalog revision changed")
            updated = self.next_channels(current, config.channels).model_copy(update={
                "rejected_channels": config.rejected_channels,
            })
            if restore_management_receipts:
                updated = updated.model_copy(update={"management_receipts": config.management_receipts})
            self._write_model(self.channels_path, updated)
            return updated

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
            except ValidationError:
                raise ConfigStoreError("refusing to persist invalid channel configuration") from None
            if path == self.channels_path and self._channel_mutations is not None:
                self._channel_mutations.before_write()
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
