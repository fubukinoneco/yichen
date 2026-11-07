from __future__ import annotations

import hashlib
import json
import os
import tempfile
import threading
from pathlib import Path
from typing import Any

from pydantic import BaseModel, ValidationError

from .contracts import (
    ChannelConfig,
    ChannelsConfig,
    DEFAULT_WORKBENCH_BASE_PROMPT,
    LEGACY_DEFAULT_WORKBENCH_BASE_PROMPTS,
    LOCAL_LLAMA_ADAPTER,
    RuntimeConfig,
    SUPPORTED_ADAPTERS,
    SYSTEM_LOCAL_CHANNEL_ID,
    SYSTEM_LOCAL_CHANNEL_PREFIX,
    WebSearchSettingsConfig,
    WorkbenchSettingsConfig,
)

LEGACY_LOCAL_CHANNEL_IDS = frozenset(
    {"local_placeholder", "local_speech", "local_qwen", SYSTEM_LOCAL_CHANNEL_ID}
)
PACKAGED_CHANNEL_RECONCILIATION_REVISION = "workbench-default-channels-v2"
DEEPSEEK_DEFAULT_CHANNEL_ID = "deepseek"
DEEPSEEK_DEFAULT_MODEL_ID = "deepseek_flash"
DEEPSEEK_OFFICIAL_BASE_URL = "https://api.deepseek.com"
MUTABLE_RUNTIME_SETTINGS = frozenset(
    {
        "worker_threads",
        "max_active_jobs",
        "queue_capacity",
        "request_timeout_seconds",
        "max_retries",
    }
)


class WorkbenchConfigStoreError(RuntimeError):
    pass


class WorkbenchConfigStore:
    """Identity-scoped workbench configuration with atomic persistence.

    ``resource_config_dir`` is immutable packaged input. ``data_config_dir`` is
    the only writable source used after initialization.  A legacy Star Forge
    catalog may be copied once, but is never read again after that migration.
    """

    def __init__(
        self,
        data_config_dir: str | Path,
        resource_config_dir: str | Path | None = None,
    ) -> None:
        self.data_config_dir = Path(data_config_dir).resolve()
        self.resource_config_dir = Path(
            resource_config_dir or Path(__file__).with_name("config")
        ).resolve()
        self._lock = threading.RLock()

    @property
    def channels_path(self) -> Path:
        return self.data_config_dir / "channels.json"

    @property
    def runtime_path(self) -> Path:
        return self.data_config_dir / "runtime.json"

    @property
    def settings_path(self) -> Path:
        return self.data_config_dir / "settings.json"

    @property
    def search_path(self) -> Path:
        return self.data_config_dir / "search.json"

    def initialize(self, *, legacy_channels_path: str | Path | None = None) -> None:
        with self._lock:
            self._validate_resource_configuration()
            channels_preexisted = self.channels_path.is_file()
            settings_preexisted = self.settings_path.is_file()
            self._initialize_missing_configuration()
            self.load_all()
            self._reconcile_search_settings()
            if legacy_channels_path is not None:
                self._copy_legacy_channels_once(
                    Path(legacy_channels_path),
                    preserve_existing_channels=channels_preexisted,
                )
            self._reconcile_packaged_default_channels()
            self._reconcile_system_channels()
            self._adopt_packaged_default_route_once(
                settings_preexisted=settings_preexisted
            )
            self._reconcile_workbench_settings()
            self.load_all()
            self.load_search()

    def load_runtime(self) -> RuntimeConfig:
        return self._load_model(self.runtime_path, RuntimeConfig)

    def load_channels(self) -> ChannelsConfig:
        return self._load_model(self.channels_path, ChannelsConfig)

    def load_settings(self) -> WorkbenchSettingsConfig:
        return self._load_model(self.settings_path, WorkbenchSettingsConfig)

    def load_search(self) -> WebSearchSettingsConfig:
        return self._load_model(self.search_path, WebSearchSettingsConfig)

    def load_all(
        self,
    ) -> tuple[RuntimeConfig, ChannelsConfig, WorkbenchSettingsConfig]:
        return self.load_runtime(), self.load_channels(), self.load_settings()

    def save_runtime(self, runtime: RuntimeConfig) -> RuntimeConfig:
        with self._lock:
            validated = RuntimeConfig.model_validate(runtime.model_dump(mode="json"))
            self._write_model(self.runtime_path, validated)
            return validated

    def patch_runtime(self, **updates: Any) -> RuntimeConfig:
        """Atomically validate and apply the supported live runtime controls."""

        unknown = set(updates) - MUTABLE_RUNTIME_SETTINGS
        if unknown:
            raise WorkbenchConfigStoreError(
                "unknown runtime settings: " + ", ".join(sorted(unknown))
            )
        with self._lock:
            current = self.load_runtime()
            payload = current.model_dump(mode="json")
            payload.update(updates)
            try:
                validated = RuntimeConfig.model_validate(payload)
            except (TypeError, ValueError, ValidationError) as error:
                raise WorkbenchConfigStoreError(
                    f"invalid runtime settings: {error}"
                ) from error
            self._write_model(self.runtime_path, validated)
            return validated

    def load_templates(self) -> list[ChannelConfig]:
        root = self.resource_config_dir / "templates"
        try:
            templates = [
                ChannelConfig.model_validate(self._read_json(path))
                for path in sorted(root.glob("*.json"))
            ]
        except (OSError, ValueError, ValidationError) as error:
            raise WorkbenchConfigStoreError(
                f"invalid workbench provider template: {error}"
            ) from error
        return templates

    def add_channel(self, channel: ChannelConfig) -> ChannelsConfig:
        with self._lock:
            if channel.system_managed or _reserved_system_channel_id(
                channel.channel_id
            ):
                raise WorkbenchConfigStoreError(
                    "system-managed channels cannot be added"
                )
            current = self.load_channels()
            if any(item.channel_id == channel.channel_id for item in current.channels):
                raise WorkbenchConfigStoreError(
                    f"channel already exists: {channel.channel_id}"
                )
            updated = ChannelsConfig(
                channels=[*current.channels, self._validated_channel(channel)]
            )
            self._write_model(self.channels_path, updated)
            return updated

    def update_channel(
        self,
        original_channel_id: str,
        channel: ChannelConfig,
    ) -> ChannelsConfig:
        with self._lock:
            if original_channel_id != channel.channel_id:
                raise WorkbenchConfigStoreError("channel_id cannot be changed")
            current = self.load_channels()
            existing = next(
                (
                    item
                    for item in current.channels
                    if item.channel_id == original_channel_id
                ),
                None,
            )
            if channel.system_managed or (
                existing is not None and existing.system_managed
            ):
                raise WorkbenchConfigStoreError(
                    "system-managed channels cannot be updated"
                )
            found = False
            channels: list[ChannelConfig] = []
            for item in current.channels:
                if item.channel_id == original_channel_id:
                    channels.append(self._validated_channel(channel))
                    found = True
                else:
                    channels.append(item)
            if not found:
                raise WorkbenchConfigStoreError(
                    f"channel not found: {original_channel_id}"
                )
            updated = ChannelsConfig(channels=channels)
            self._write_model(self.channels_path, updated)
            return updated

    def delete_channel(self, channel_id: str) -> ChannelsConfig:
        with self._lock:
            current = self.load_channels()
            existing = next(
                (
                    channel
                    for channel in current.channels
                    if channel.channel_id == channel_id
                ),
                None,
            )
            if existing is not None and existing.system_managed:
                raise WorkbenchConfigStoreError(
                    "system-managed channels cannot be deleted"
                )
            channels = [
                channel
                for channel in current.channels
                if channel.channel_id != channel_id
            ]
            if len(channels) == len(current.channels):
                raise WorkbenchConfigStoreError(f"channel not found: {channel_id}")
            updated = ChannelsConfig(channels=channels)
            self._write_model(self.channels_path, updated)
            return updated

    def replace_channels(self, channels: ChannelsConfig) -> ChannelsConfig:
        with self._lock:
            validated = ChannelsConfig.model_validate(channels.model_dump(mode="json"))
            validated = self._with_system_channels(validated)
            self._write_model(self.channels_path, validated)
            return validated

    def save_settings(
        self,
        settings: WorkbenchSettingsConfig,
    ) -> WorkbenchSettingsConfig:
        with self._lock:
            validated = WorkbenchSettingsConfig.model_validate(
                settings.model_dump(mode="json")
            )
            self._write_model(self.settings_path, validated)
            return validated

    def patch_settings(self, **updates: Any) -> WorkbenchSettingsConfig:
        """Atomically validate and apply a partial settings update."""

        unknown = set(updates) - set(WorkbenchSettingsConfig.model_fields)
        if unknown:
            raise WorkbenchConfigStoreError(
                "unknown workbench settings: " + ", ".join(sorted(unknown))
            )
        with self._lock:
            current = self.load_settings()
            payload = current.model_dump(mode="json")
            payload.update(updates)
            try:
                validated = WorkbenchSettingsConfig.model_validate(payload)
            except (TypeError, ValueError, ValidationError) as error:
                raise WorkbenchConfigStoreError(
                    f"invalid workbench settings: {error}"
                ) from error
            self._write_model(self.settings_path, validated)
            return validated

    def save_search(
        self,
        settings: WebSearchSettingsConfig,
    ) -> WebSearchSettingsConfig:
        with self._lock:
            validated = WebSearchSettingsConfig.model_validate(
                settings.model_dump(mode="json")
            )
            self._write_model(self.search_path, validated)
            return validated

    def _validate_resource_configuration(self) -> None:
        try:
            self._load_model(
                self.resource_config_dir / "runtime.json",
                RuntimeConfig,
            )
            self._load_model(
                self.resource_config_dir / "channels.json",
                ChannelsConfig,
            )
            self._load_model(
                self.resource_config_dir / "settings.json",
                WorkbenchSettingsConfig,
            )
            self._load_model(
                self.resource_config_dir / "search.json",
                WebSearchSettingsConfig,
            )
            self.load_templates()
        except WorkbenchConfigStoreError:
            raise
        except Exception as error:
            raise WorkbenchConfigStoreError(
                "packaged workbench configuration is invalid"
            ) from error

    def _initialize_missing_configuration(self) -> None:
        try:
            self.data_config_dir.mkdir(parents=True, exist_ok=True)
            for filename in (
                "runtime.json",
                "channels.json",
                "settings.json",
                "search.json",
            ):
                target = self.data_config_dir / filename
                if target.exists():
                    continue
                self._write_json(
                    target,
                    self._read_json(self.resource_config_dir / filename),
                )
        except (OSError, ValueError, json.JSONDecodeError) as error:
            raise WorkbenchConfigStoreError(
                f"failed to initialize workbench configuration: {error}"
            ) from error

    def _reconcile_system_channels(self) -> None:
        current = self.load_channels()
        reconciled = self._with_system_channels(current)
        if reconciled.model_dump(mode="json") != current.model_dump(mode="json"):
            self._write_model(self.channels_path, reconciled)

    def _reconcile_packaged_default_channels(self) -> None:
        """Adopt newly packaged default channels into an existing data root once.

        ``_initialize_missing_configuration`` only copies packaged files when the
        identity has no config yet.  Identities initialized by an older catalog
        would otherwise never receive later packaged default channels (for
        example the vision / embedding / rerank channels).  This one-time pass
        adds packaged non-system channels that are missing, preserves every
        existing channel untouched, and writes a marker so later deletions stay
        deleted instead of being resurrected on every startup. Revision 2 also
        gives the official, empty DeepSeek stub its packaged default model. It
        never changes a populated channel or a custom endpoint.
        """

        marker = self.data_config_dir / "packaged_channel_reconciliation.json"
        marker_preexisted = marker.is_file()
        marker_payload: dict[str, Any] = {}
        if marker_preexisted:
            try:
                marker_payload = self._read_json(marker)
            except (OSError, ValueError, json.JSONDecodeError):
                marker_payload = {}
            if marker_payload.get("revision") == (
                PACKAGED_CHANNEL_RECONCILIATION_REVISION
            ):
                return
        packaged = self._load_model(
            self.resource_config_dir / "channels.json",
            ChannelsConfig,
        )
        current = self.load_channels()
        by_id = {channel.channel_id: channel for channel in current.channels}
        prior_adopted = marker_payload.get("adopted_channel_ids")
        adopted = {
            str(channel_id)
            for channel_id in prior_adopted or []
            if isinstance(channel_id, str)
        } if isinstance(prior_adopted, list) else set()
        newly_adopted: set[str] = set()
        for channel in packaged.channels:
            if channel.system_managed:
                continue
            existing = by_id.get(channel.channel_id)
            if existing is None:
                # A prior marker means the catalog was already reconciled. Do
                # not resurrect a channel the user intentionally deleted.
                if marker_preexisted:
                    continue
                by_id[channel.channel_id] = channel.model_copy(deep=True)
                adopted.add(channel.channel_id)
                newly_adopted.add(channel.channel_id)
                continue
            if not self._is_official_empty_deepseek_stub(existing):
                continue
            packaged_model = next(
                (
                    model
                    for model in channel.models
                    if model.model_id == DEEPSEEK_DEFAULT_MODEL_ID
                ),
                None,
            )
            if packaged_model is None:
                continue
            by_id[channel.channel_id] = existing.model_copy(
                update={"models": [packaged_model.model_copy(deep=True)]},
                deep=True,
            )
            newly_adopted.add(
                f"{channel.channel_id}/{packaged_model.model_id}"
            )
        if newly_adopted:
            merged = ChannelsConfig(channels=list(by_id.values()))
            self._write_model(self.channels_path, merged)
        self._write_json(
            marker,
            {
                "schema_version": "1.0",
                "revision": PACKAGED_CHANNEL_RECONCILIATION_REVISION,
                "adopted_channel_ids": sorted(adopted),
                "adopted_model_routes": sorted(
                    route for route in newly_adopted if "/" in route
                ),
            },
        )

    @staticmethod
    def _is_official_empty_deepseek_stub(channel: ChannelConfig) -> bool:
        return (
            channel.channel_id == DEEPSEEK_DEFAULT_CHANNEL_ID
            and channel.provider_id == "deepseek"
            and channel.adapter == "deepseek"
            and channel.channel_role == "chat"
            and not channel.system_managed
            and channel.base_url.rstrip("/") == DEEPSEEK_OFFICIAL_BASE_URL
            and channel.auth_kind == "bearer"
            and not channel.models
        )

    def _reconcile_search_settings(self) -> None:
        current_payload = self._read_json(self.search_path)
        canonical = self.load_search()
        if canonical.model_dump(mode="json") != current_payload:
            self._write_model(self.search_path, canonical)

    def _reconcile_workbench_settings(self) -> None:
        current_payload = self._read_json(self.settings_path)
        canonical = self.load_settings()
        if canonical.base_prompt in LEGACY_DEFAULT_WORKBENCH_BASE_PROMPTS:
            canonical = canonical.model_copy(
                update={"base_prompt": DEFAULT_WORKBENCH_BASE_PROMPT}
            )
        if canonical.model_dump(mode="json") != current_payload:
            self._write_model(self.settings_path, canonical)

    def _adopt_packaged_default_route_once(
        self,
        *,
        settings_preexisted: bool,
    ) -> None:
        marker = self.data_config_dir / "builtin_catalog_reconciliation.json"
        current = self.load_settings()
        packaged = self._load_model(
            self.resource_config_dir / "settings.json",
            WorkbenchSettingsConfig,
        )
        adopted = False
        local_channel = next(
            (
                channel
                for channel in self.load_channels().channels
                if channel.system_managed and channel.adapter == LOCAL_LLAMA_ADAPTER
            ),
            None,
        )
        if (
            not settings_preexisted
            and current.default_chat_route == packaged.default_chat_route
            and packaged.default_chat_route is not None
            and local_channel is not None
            and any(
                model.model_id == packaged.default_chat_route.get("model_id")
                for model in local_channel.models
            )
        ):
            translated = {
                "channel_id": local_channel.channel_id,
                "model_id": packaged.default_chat_route["model_id"],
            }
            if current.default_chat_route != translated:
                current = WorkbenchSettingsConfig.model_validate(
                    {
                        **current.model_dump(mode="json"),
                        "default_chat_route": translated,
                    }
                )
                self._write_model(self.settings_path, current)
            adopted = True
        if marker.is_file():
            return
        if (
            current.default_chat_route is None
            and packaged.default_chat_route is not None
        ):
            packaged_route = packaged.default_chat_route
            route_channel = next(
                (
                    channel
                    for channel in self.load_channels().channels
                    if channel.channel_id == packaged_route.get("channel_id")
                ),
                None,
            )
            can_adopt_packaged = (
                route_channel is not None
                and route_channel.enabled
                and route_channel.credential_ready
                and any(
                    model.model_id == packaged_route.get("model_id")
                    for model in route_channel.models
                )
            )
            can_adopt_local = local_channel is not None and any(
                model.model_id == packaged_route.get("model_id")
                for model in local_channel.models
            )
            if can_adopt_packaged:
                self._write_model(
                    self.settings_path,
                    WorkbenchSettingsConfig.model_validate(
                        {
                            **current.model_dump(mode="json"),
                            "default_chat_route": packaged_route,
                        }
                    ),
                )
                adopted = True
            elif can_adopt_local:
                self._write_model(
                    self.settings_path,
                    WorkbenchSettingsConfig.model_validate(
                        {
                            **current.model_dump(mode="json"),
                            "default_chat_route": {
                                "channel_id": local_channel.channel_id,
                                "model_id": packaged.default_chat_route["model_id"],
                            },
                        }
                    ),
                )
                adopted = True
        self._write_json(
            marker,
            {
                "schema_version": "1.0",
                "catalog_revision": "qwen3.5-local-v1",
                "adopted_default_route": adopted,
            },
        )

    def _with_system_channels(self, current: ChannelsConfig) -> ChannelsConfig:
        packaged = self._load_model(
            self.resource_config_dir / "channels.json",
            ChannelsConfig,
        )
        canonical = [
            channel.model_copy(deep=True)
            for channel in packaged.channels
            if channel.system_managed
        ]
        user_channels = [
            channel.model_copy(deep=True)
            for channel in current.channels
            if not channel.system_managed
        ]
        existing_system = [
            channel
            for channel in current.channels
            if channel.system_managed
        ]
        if self.channels_path.is_file():
            persisted_system = [
                channel
                for channel in self.load_channels().channels
                if channel.system_managed
            ]
            known_ids = {channel.channel_id for channel in existing_system}
            existing_system.extend(
                channel
                for channel in persisted_system
                if channel.channel_id not in known_ids
            )
        occupied = {channel.channel_id for channel in user_channels}
        resolved_system: list[ChannelConfig] = []
        for channel in canonical:
            previous = next(
                (
                    candidate
                    for candidate in existing_system
                    if candidate.provider_id == channel.provider_id
                    and candidate.adapter == channel.adapter
                    and candidate.channel_id not in occupied
                ),
                None,
            )
            channel_id = (
                previous.channel_id if previous is not None else channel.channel_id
            )
            if channel_id in occupied:
                channel_id = SYSTEM_LOCAL_CHANNEL_PREFIX
                suffix = 2
                while channel_id in occupied:
                    channel_id = f"{SYSTEM_LOCAL_CHANNEL_PREFIX}_{suffix}"
                    suffix += 1
            if channel.channel_id != channel_id:
                channel = channel.model_copy(update={"channel_id": channel_id})
            occupied.add(channel_id)
            resolved_system.append(channel)
        return ChannelsConfig(channels=[*resolved_system, *user_channels])

    def _copy_legacy_channels_once(
        self,
        source: Path,
        *,
        preserve_existing_channels: bool,
    ) -> None:
        marker = self.data_config_dir / "legacy_catalog_copy.json"
        if marker.exists() or not source.is_file():
            return
        copied: list[str] = []
        rejected: list[dict[str, str]] = []
        try:
            source_payload = self._read_json(source)
            candidates = source_payload.get("channels")
            if not isinstance(candidates, list):
                raise ValueError("legacy channel catalog has no channels list")
            current = self.load_channels()
            by_id = {channel.channel_id: channel for channel in current.channels}
            for candidate in candidates:
                channel_id = (
                    str(candidate.get("channel_id") or "")
                    if isinstance(candidate, dict)
                    else ""
                )
                adapter = (
                    str(candidate.get("adapter") or "")
                    if isinstance(candidate, dict)
                    else ""
                )
                if (
                    channel_id in LEGACY_LOCAL_CHANNEL_IDS
                    or adapter == LOCAL_LLAMA_ADAPTER
                ):
                    rejected.append(
                        {"channel_id": channel_id, "reason": "local_channel_excluded"}
                    )
                    continue
                if adapter not in SUPPORTED_ADAPTERS:
                    if channel_id:
                        rejected.append(
                            {
                                "channel_id": channel_id,
                                "reason": "adapter_not_supported",
                            }
                        )
                    continue
                try:
                    normalized = dict(candidate)
                    normalized.pop("credential_ref", None)
                    normalized.setdefault("api_key", "")
                    supported_operations = {"chat", "embedding", "rerank"}
                    models: list[dict[str, Any]] = []
                    for raw_model in normalized.get("models") or []:
                        if not isinstance(raw_model, dict):
                            continue
                        operations = [
                            operation
                            for operation in raw_model.get("operations") or []
                            if operation in supported_operations
                        ]
                        if not operations:
                            continue
                        model = dict(raw_model)
                        model["operations"] = operations
                        models.append(model)
                    normalized["models"] = models
                    if normalized.get("enabled") and not models:
                        normalized["enabled"] = False
                    channel = ChannelConfig.model_validate(normalized)
                except (TypeError, ValidationError, ValueError):
                    rejected.append(
                        {
                            "channel_id": channel_id or "unknown",
                            "reason": "channel_invalid",
                        }
                    )
                    continue
                if preserve_existing_channels and channel.channel_id in by_id:
                    rejected.append(
                        {
                            "channel_id": channel.channel_id,
                            "reason": "existing_channel_preserved",
                        }
                    )
                    continue
                by_id[channel.channel_id] = channel
                copied.append(channel.channel_id)
            merged = ChannelsConfig(channels=list(by_id.values()))
            self._write_model(self.channels_path, merged)
            digest = hashlib.sha256(source.read_bytes()).hexdigest()
            self._write_json(
                marker,
                {
                    "schema_version": "1.0",
                    "source": "legacy_star_forge_catalog",
                    "source_sha256": digest,
                    "copied_channel_ids": sorted(copied),
                    "rejected": rejected,
                },
            )
        except (OSError, ValueError, json.JSONDecodeError) as error:
            raise WorkbenchConfigStoreError(
                f"failed to copy the legacy channel catalog: {error}"
            ) from error

    @staticmethod
    def _validated_channel(channel: ChannelConfig) -> ChannelConfig:
        return ChannelConfig.model_validate(channel.model_dump(mode="json"))

    def _load_model(self, path: Path, model: type[Any]) -> Any:
        try:
            return model.model_validate(self._read_json(path))
        except (OSError, ValueError, json.JSONDecodeError, ValidationError) as error:
            raise WorkbenchConfigStoreError(
                f"invalid workbench configuration {path.name}: {error}"
            ) from error

    @staticmethod
    def _read_json(path: Path) -> dict[str, Any]:
        with path.open("r", encoding="utf-8") as handle:
            value = json.load(handle)
        if not isinstance(value, dict):
            raise ValueError("configuration root must be an object")
        return value

    def _write_model(self, path: Path, model: BaseModel) -> None:
        self._write_json(path, model.model_dump(mode="json"))

    @staticmethod
    def _write_json(path: Path, value: dict[str, Any]) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        payload = (
            json.dumps(
                value,
                ensure_ascii=False,
                indent=2,
                allow_nan=False,
            )
            + "\n"
        )
        temporary_name: str | None = None
        try:
            with tempfile.NamedTemporaryFile(
                "w",
                encoding="utf-8",
                newline="\n",
                dir=path.parent,
                prefix=f".{path.name}.",
                suffix=".tmp",
                delete=False,
            ) as handle:
                temporary_name = handle.name
                handle.write(payload)
                handle.flush()
                os.fsync(handle.fileno())
            try:
                os.chmod(temporary_name, 0o600)
            except OSError:
                pass
            os.replace(temporary_name, path)
        except OSError as error:
            if temporary_name:
                Path(temporary_name).unlink(missing_ok=True)
            raise WorkbenchConfigStoreError(
                f"failed to save workbench configuration: {error}"
            ) from error


def _reserved_system_channel_id(channel_id: str) -> bool:
    return channel_id == SYSTEM_LOCAL_CHANNEL_ID or channel_id.startswith(
        SYSTEM_LOCAL_CHANNEL_PREFIX
    )
