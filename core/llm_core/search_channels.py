from __future__ import annotations

import json
import os
import tempfile
import threading
from contextlib import contextmanager, nullcontext
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, SecretStr, ValidationError, field_validator, model_validator

from core.web_search import SearchProviderError, search_web
from core.llm_core.channel_permit import ChannelPermitUnavailable, catalog_write_permit, physical_channel_permit
from core.llm_core.channel_registry import canonical_sha256
from core.llm_core.config_store import ConfigStoreError

SearchBackend = Literal["local_no_api", "deepseek_api"]
SearchConsumer = Literal["beichen", "workbench"]
_BACKENDS = ("local_no_api", "deepseek_api")
_CONSUMERS = ("beichen", "workbench")
_MAX_CONFIGURATION_BYTES = 128 * 1024
_MAX_REVISION = 2**53 - 1


class _SearchSettings(BaseModel):
    """The former single-channel file, read without changing the user's data."""

    model_config = ConfigDict(extra="forbid", strict=True)

    schema_version: Literal["1.0"] = "1.0"
    revision: int = Field(default=0, ge=0, le=_MAX_REVISION)
    credential_generation: int | None = Field(default=None, ge=0, le=_MAX_REVISION)
    routing_generation: int = Field(default=0, ge=0, le=_MAX_REVISION)
    backend: Literal["local_no_api", "deepseek_api"] = "local_no_api"
    default_limit: int = Field(default=5, ge=1, le=10)
    request_timeout_seconds: float = Field(default=15.0, ge=2.0, le=60.0)
    api_key: SecretStr = Field(default_factory=lambda: SecretStr(""))

    @field_validator("api_key")
    @classmethod
    def bounded_key(cls, value: SecretStr) -> SecretStr:
        key = value.get_secret_value()
        if len(key) > 8192 or any(character.isspace() for character in key):
            raise ValueError("invalid search credential")
        return value


class _SearchChannel(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    enabled: bool
    default_limit: int = Field(ge=1, le=10)
    request_timeout_seconds: float = Field(ge=2.0, le=60.0)
    activation_generation: int = Field(ge=0, le=_MAX_REVISION)
    credential_generation: int = Field(ge=0, le=_MAX_REVISION)
    policy_revision: int = Field(ge=0, le=_MAX_REVISION)
    api_key: SecretStr = Field(default_factory=lambda: SecretStr(""))

    _bounded_key = field_validator("api_key")(_SearchSettings.bounded_key)

    @property
    def credential_present(self) -> bool:
        return bool(self.api_key.get_secret_value())


class _SearchPrimary(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    backend: SearchBackend
    generation: int = Field(ge=0, le=_MAX_REVISION)
    policy_revision: int = Field(ge=0, le=_MAX_REVISION)


@dataclass(frozen=True, slots=True)
class _ResolvedSearchChannel:
    revision: int
    consumer: SearchConsumer
    backend: SearchBackend
    generation: int
    policy_revision: int
    channel: _SearchChannel = field(repr=False)

    @property
    def default_limit(self) -> int:
        return self.channel.default_limit

    @property
    def request_timeout_seconds(self) -> float:
        return self.channel.request_timeout_seconds

    @property
    def api_key(self) -> SecretStr:
        return self.channel.api_key

    @property
    def permit_id(self) -> str:
        # Model channel IDs cannot contain spaces and cannot claim this slot.
        return f"beichen search:{self.backend}"

    @property
    def safety_grant(self) -> str | None:
        if not self.channel.enabled or (self.backend == "deepseek_api" and not self.channel.credential_present):
            return None
        return canonical_sha256({
            "backend": self.backend,
            "consumer": self.consumer,
            "routing_generation": self.generation,
            "activation_generation": self.channel.activation_generation,
            "credential_generation": self.channel.credential_generation,
        })


class _SearchCatalog(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    schema_version: Literal["2.0"] = "2.0"
    revision: int = Field(ge=0, le=_MAX_REVISION)
    channels: dict[SearchBackend, _SearchChannel]
    primary: dict[SearchConsumer, _SearchPrimary]

    @model_validator(mode="after")
    def validate_routes(self):
        if set(self.channels) != set(_BACKENDS) or set(self.primary) != set(_CONSUMERS):
            raise ValueError("search catalog is incomplete")
        local = self.channels["local_no_api"]
        if local.credential_present or local.credential_generation:
            raise ValueError("360 search has no credential binding")
        if any(not self.channels[selection.backend].enabled for selection in self.primary.values()):
            raise ValueError("a primary search channel is disabled")
        if any(row.policy_revision > self.revision for row in self.channels.values()) or any(
            selection.policy_revision > self.revision for selection in self.primary.values()
        ):
            raise ValueError("search policy revision is invalid")
        return self

    @classmethod
    def from_legacy(cls, value: _SearchSettings) -> _SearchCatalog:
        # Both consumers used the same route before independent selection.
        defaults = {"enabled": True, "default_limit": 5, "request_timeout_seconds": 15.0,
                    "activation_generation": 0, "policy_revision": 0}
        channels = {
            "local_no_api": _SearchChannel(**defaults, credential_generation=0),
            "deepseek_api": _SearchChannel(
                **defaults,
                api_key=value.api_key,
                credential_generation=(value.credential_generation if value.credential_generation is not None
                                       else int(bool(value.api_key.get_secret_value()))),
            ),
        }
        channels[value.backend] = channels[value.backend].model_copy(update={
            "default_limit": value.default_limit, "request_timeout_seconds": value.request_timeout_seconds,
            "policy_revision": value.revision,
        })
        return cls(
            revision=value.revision, channels=channels,
            primary={consumer: _SearchPrimary(backend=value.backend, generation=value.routing_generation, policy_revision=0)
                     for consumer in _CONSUMERS},
        )

    def primary_channel(self, consumer: SearchConsumer) -> _ResolvedSearchChannel:
        selected = self.primary[consumer]
        channel = self.channels[selected.backend]
        return _ResolvedSearchChannel(
            self.revision, consumer, selected.backend, selected.generation,
            max(selected.policy_revision, channel.policy_revision), channel,
        )


class SearchChannelError(RuntimeError):
    def __init__(self, code: str, message: str):
        self.code = code
        super().__init__(message)


class BeichenSearchChannels:
    """Beichen's search registration, usable without launching Beichen."""

    def __init__(self, path: Path, *, error_type=SearchChannelError, search_provider=None,
                 channel_permit_root: Path | None = None) -> None:
        self._path = path
        self._permit_root = path.parent if channel_permit_root is None else channel_permit_root
        self._lock = threading.RLock()
        self._error_type = error_type
        self._search_provider = search_provider or search_web
        self._channel_mutations = None

    def bind_channel_mutations(self, owner) -> None:
        if self._channel_mutations is not None:
            raise ConfigStoreError("search channel mutation authority is already installed")
        self._channel_mutations = owner

    def snapshot(self) -> dict[str, Any]:
        return self._snapshot(self.read_configuration())

    def read_configuration(self) -> _SearchCatalog:
        """Trusted in-process consumer input, never a renderer response."""
        with self._lock:
            value = self._read()
            return _SearchCatalog.from_legacy(value) if isinstance(value, _SearchSettings) else value

    @staticmethod
    def safety_projection(value: _SearchCatalog) -> dict:
        # The authenticated host fence grants only Workbench's own route.
        return {
            "search_revision": value.revision,
            "search_grant": value.primary_channel("workbench").safety_grant,
        }

    def apply(self, request: dict[str, Any]) -> dict[str, Any]:
        try:
            self._path.parent.mkdir(parents=True, exist_ok=True)
            owner = self._channel_mutations
            with (nullcontext() if owner is None else owner.mutation(),
                  self._lock, catalog_write_permit(self._permit_root, filename=".search-channel-catalog.lock")):
                return self._apply_locked(request)
        except (OSError, ChannelPermitUnavailable, ConfigStoreError):
            raise self._error("configuration_write_failed") from None

    def apply_from_native_editor(self, request: dict[str, Any]) -> dict[str, Any]:
        result = self.apply(request)
        if self._channel_mutations is not None:
            try:
                self._channel_mutations.require_publication_confirmed()
            except ConfigStoreError:
                raise self._error("result_unknown") from None
        return result

    def _apply_locked(self, request: dict[str, Any]) -> dict[str, Any]:
        current = self._read()
        if not isinstance(request, dict):
            raise self._error("invalid_request")
        expected = request.get("expected_revision")
        if type(expected) is not int or expected != current.revision:
            raise self._error("revision_conflict")
        kind = request.get("mutation_kind")
        if not isinstance(kind, str):
            raise self._error("invalid_request")
        if kind in {"replace_policy", "set_credential", "clear_credential"}:
            if not isinstance(current, _SearchSettings):
                raise self._error("invalid_request")
            # Legacy mutations cannot collapse already independent routes into one.
            updated = self._apply_legacy(current, kind, request)
            self._write(updated)
            return self._snapshot(_SearchCatalog.from_legacy(updated))

        catalog = _SearchCatalog.from_legacy(current) if isinstance(current, _SearchSettings) else current
        common = {"expected_revision", "mutation_kind", "channel_id"}
        channel_id = request.get("channel_id")
        if channel_id not in _BACKENDS:
            raise self._error("invalid_request")
        value = catalog.model_dump(mode="python")
        revision = catalog.revision + 1
        previous = catalog.channels[channel_id]
        channel = value["channels"][channel_id]
        if kind == "update_channel":
            fields = {"enabled", "default_limit", "request_timeout_seconds"}
            has_credential = "credential_value" in request
            allowed = common | fields | ({"credential_value"} if has_credential and channel_id == "deepseek_api" else set())
            if set(request) != allowed or type(request["enabled"]) is not bool:
                raise self._error("invalid_request")
            if not request["enabled"] and any(route.backend == channel_id for route in catalog.primary.values()):
                raise self._error("channel_in_use")
            channel.update({key: request[key] for key in fields})
            if channel["enabled"] != previous.enabled:
                channel["activation_generation"] += 1
            if has_credential:
                key = request["credential_value"]
                if not isinstance(key, str) or not key:
                    raise self._error("invalid_request")
                if key != previous.api_key.get_secret_value():
                    channel.update(api_key=key, credential_generation=previous.credential_generation + 1)
            if channel != previous.model_dump(mode="python"):
                channel["policy_revision"] = revision
        elif kind == "clear_channel_credential":
            if set(request) != common or channel_id != "deepseek_api":
                raise self._error("invalid_request")
            if previous.credential_present:
                channel.update(api_key="", credential_generation=previous.credential_generation + 1, policy_revision=revision)
        elif kind == "set_primary":
            consumer = request.get("consumer")
            if set(request) != common | {"consumer"} or consumer not in _CONSUMERS:
                raise self._error("invalid_request")
            if not previous.enabled or (channel_id == "deepseek_api" and not previous.credential_present):
                raise self._error("channel_unavailable")
            primary = value["primary"][consumer]
            if primary["backend"] != channel_id:
                primary.update(backend=channel_id, generation=primary["generation"] + 1, policy_revision=revision)
        else:
            raise self._error("invalid_request")
        value["revision"] = revision
        try:
            updated = _SearchCatalog.model_validate(value)
        except ValidationError:
            raise self._error("invalid_request") from None
        self._write(updated)
        return self._snapshot(updated)

    def _apply_legacy(self, current: _SearchSettings, kind: str, request: dict[str, Any]) -> _SearchSettings:
        common = {"expected_revision", "mutation_kind"}
        value = current.model_dump(mode="python")
        if kind == "replace_policy":
            fields = {"backend", "default_limit", "request_timeout_seconds"}
            if set(request) != common | fields:
                raise self._error("invalid_request")
            value.update({key: request[key] for key in fields})
            if value["backend"] != current.backend:
                value["routing_generation"] = current.routing_generation + 1
        else:
            required = common | ({"credential_value"} if kind == "set_credential" else set())
            if set(request) != required or current.backend != "deepseek_api":
                raise self._error("invalid_request")
            key = request.get("credential_value", "")
            if not isinstance(key, str) or (kind == "set_credential" and not key):
                raise self._error("invalid_request")
            previous_key = current.api_key.get_secret_value()
            if key != previous_key:
                generation = current.credential_generation
                value["credential_generation"] = (generation if generation is not None else int(bool(previous_key))) + 1
            value["api_key"] = key
        value["revision"] = current.revision + 1
        try:
            return _SearchSettings.model_validate(value)
        except ValidationError:
            raise self._error("invalid_request") from None

    def search(self, *, query: str, limit: int | None = None) -> dict[str, Any]:
        try:
            with self.execution_permit() as settings:
                result = self._search_provider(
                    settings.backend, query,
                    limit=settings.default_limit if limit is None else limit,
                    api_key=settings.api_key.get_secret_value() if settings.backend == "deepseek_api" else "",
                    timeout_seconds=settings.request_timeout_seconds,
                )
        except SearchProviderError as error:
            raise self._error(error.code) from None
        except ChannelPermitUnavailable:
            raise self._error("timeout") from None
        rows = [
            {"title": item["title"], "href": item["url"], "body": item["snippet"],
             **({"published_at": item["published_at"]} if item.get("published_at") else {})}
            for item in result.results
        ]
        return {
            "success": bool(rows), "query": query, "backend": settings.backend,
            "search_source": result.provider, "is_mock": False, "warning": "",
            "result_count": len(rows), "top_5": rows[:5], "_full_results": rows,
            "truncated": result.truncated,
        }

    @contextmanager
    def execution_permit(self, *, cancelled=None):
        self._path.parent.mkdir(parents=True, exist_ok=True)
        initial = self.read_configuration().primary_channel("beichen")
        grant = initial.safety_grant
        with physical_channel_permit(
            self._permit_root, initial.permit_id, 1,
            timeout_seconds=min(30.0, initial.request_timeout_seconds), cancelled=cancelled,
        ):
            current = self.read_configuration().primary_channel("beichen")
            if current.safety_grant != grant:
                raise self._error("configuration_changed")
            yield current

    @staticmethod
    def _snapshot(value: _SearchCatalog) -> dict[str, Any]:
        rows = []
        for channel_id in _BACKENDS:
            channel = value.channels[channel_id]
            rows.append({
                "channel_id": channel_id, "enabled": channel.enabled, "default_limit": channel.default_limit,
                "request_timeout_seconds": channel.request_timeout_seconds, "credential_present": channel.credential_present,
                "availability": "disabled" if not channel.enabled else (
                    "available" if channel_id == "local_no_api" or channel.credential_present else "dormant"
                ),
            })
        selected = next(row for row in rows if row["channel_id"] == value.primary["beichen"].backend)
        return {
            "schema_version": value.schema_version, "revision": value.revision,
            "channels": rows, "primary": {consumer: route.backend for consumer, route in value.primary.items()},
            # A nonsecret compatibility read for existing private clients.
            "backend": selected["channel_id"], "default_limit": selected["default_limit"],
            "request_timeout_seconds": selected["request_timeout_seconds"],
            "credential_present": value.channels["deepseek_api"].credential_present,
            "availability": selected["availability"],
        }

    def _read(self) -> _SearchSettings | _SearchCatalog:
        try:
            if self._path.is_symlink() or self._path.is_junction():
                raise self._error("configuration_invalid")
            if not self._path.exists():
                return _SearchSettings()
            with self._path.open("rb") as stream:
                content = stream.read(_MAX_CONFIGURATION_BYTES + 1)
            if len(content) > _MAX_CONFIGURATION_BYTES:
                raise self._error("configuration_invalid")
            value = json.loads(content)
            if not isinstance(value, dict):
                raise self._error("configuration_invalid")
            if value.get("schema_version", "1.0") == "1.0":
                return _SearchSettings.model_validate(value)
            catalog = _SearchCatalog.model_validate(value)
            if "api_key" not in value["channels"]["deepseek_api"]:
                raise self._error("configuration_invalid")
            return catalog
        except (OSError, ValueError, ValidationError):
            raise self._error("configuration_invalid") from None

    def _write(self, value: _SearchSettings | _SearchCatalog) -> None:
        content = value.model_dump(mode="json")
        if isinstance(value, _SearchSettings):
            content["api_key"] = value.api_key.get_secret_value()
        else:
            content["channels"]["deepseek_api"]["api_key"] = value.channels["deepseek_api"].api_key.get_secret_value()
            content["channels"]["local_no_api"].pop("api_key")
        if self._channel_mutations is not None:
            self._channel_mutations.before_write()
        temporary: Path | None = None
        try:
            self._path.parent.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile("w", encoding="utf-8", dir=self._path.parent,
                                             prefix=".search-channels-", suffix=".tmp", delete=False) as stream:
                temporary = Path(stream.name)
                json.dump(content, stream, ensure_ascii=True, separators=(",", ":"), allow_nan=False)
                stream.flush()
                os.fsync(stream.fileno())
            os.replace(temporary, self._path)
        except OSError:
            raise self._error("configuration_write_failed") from None
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)

    def _error(self, code: str) -> RuntimeError:
        messages = {
            "revision_conflict": "搜索设置已变化，请刷新后重试。",
            "invalid_request": "搜索设置无效，请检查渠道、结果数、超时和 Key。",
            "channel_in_use": "搜索渠道正在作为主渠道使用，请先更改对应的主渠道设置。",
            "channel_unavailable": "只能选择当前可用的搜索渠道。",
            "configuration_changed": "主搜索渠道在等待期间发生变化，请重试。",
            "result_unknown": "搜索设置提交结果尚未确认，请回读核对。",
            "configuration_invalid": "搜索设置无法读取，未使用其他渠道代替。",
            "configuration_write_failed": "搜索设置未能保存，原设置未被替换。",
            "api_key_missing": "请先在北辰的搜索渠道中配置 DeepSeek API Key。",
            "authentication_failed": "DeepSeek API Key 无效，请检查北辰的搜索渠道配置。",
            "insufficient_balance": "DeepSeek 账户余额不足。",
            "query_too_long": "DeepSeek 搜索词最多支持 128 个字符，请缩短后重试。",
            "rate_limited": "搜索渠道请求过于频繁，请稍后再试。",
            "timeout": "搜索渠道超时，未切换到其他渠道。",
        }
        return self._error_type(f"hub.search.{code}", messages.get(code, "搜索渠道请求失败，未切换到其他渠道。"))
