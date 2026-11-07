from __future__ import annotations

import json
import os
import tempfile
import threading
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, ConfigDict, Field, SecretStr, ValidationError, field_validator

from core.web_search import SearchProviderError, search_web

from .errors import HubRuntimeError


class _SearchSettings(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)

    schema_version: Literal["1.0"] = "1.0"
    revision: int = Field(default=0, ge=0)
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


class BeichenSearchChannels:
    """Beichen-owned settings; the workbench has its own unrelated authority."""

    def __init__(self, path: Path) -> None:
        self._path = path
        self._lock = threading.RLock()

    def snapshot(self) -> dict[str, Any]:
        with self._lock:
            return self._snapshot(self._read())

    def apply(self, request: dict[str, Any]) -> dict[str, Any]:
        with self._lock:
            current = self._read()
            if not isinstance(request, dict):
                raise self._error("invalid_request")
            expected = request.get("expected_revision")
            if type(expected) is not int or expected != current.revision:
                raise self._error("revision_conflict")
            kind = request.get("mutation_kind")
            common = {"expected_revision", "mutation_kind"}
            value = current.model_dump(mode="python")
            if kind == "replace_policy":
                fields = {"backend", "default_limit", "request_timeout_seconds"}
                if set(request) != common | fields:
                    raise self._error("invalid_request")
                value.update({key: request[key] for key in fields})
            elif kind in {"set_credential", "clear_credential"}:
                required = common | ({"credential_value"} if kind == "set_credential" else set())
                if set(request) != required or current.backend != "deepseek_api":
                    raise self._error("invalid_request")
                key = request.get("credential_value", "")
                if not isinstance(key, str) or (kind == "set_credential" and not key):
                    raise self._error("invalid_request")
                value["api_key"] = key
            else:
                raise self._error("invalid_request")
            value["revision"] = current.revision + 1
            try:
                updated = _SearchSettings.model_validate(value)
            except ValidationError:
                raise self._error("invalid_request") from None
            self._write(updated)
            return self._snapshot(updated)

    def search(self, *, query: str, limit: int | None = None) -> dict[str, Any]:
        with self._lock:
            settings = self._read()
        try:
            result = search_web(
                settings.backend, query,
                limit=settings.default_limit if limit is None else limit,
                api_key=settings.api_key.get_secret_value() if settings.backend == "deepseek_api" else "",
                timeout_seconds=settings.request_timeout_seconds,
            )
        except SearchProviderError as error:
            raise self._error(error.code) from None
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

    @staticmethod
    def _snapshot(value: _SearchSettings) -> dict[str, Any]:
        present = bool(value.api_key.get_secret_value())
        return {
            "schema_version": value.schema_version, "revision": value.revision,
            "backend": value.backend, "default_limit": value.default_limit,
            "request_timeout_seconds": value.request_timeout_seconds,
            "credential_present": present,
            "availability": "available" if value.backend == "local_no_api" or present else "dormant",
        }

    def _read(self) -> _SearchSettings:
        try:
            if self._path.is_symlink() or self._path.is_junction():
                raise self._error("configuration_invalid")
            if not self._path.exists():
                return _SearchSettings()
            with self._path.open("rb") as stream:
                content = stream.read(32_769)
            if len(content) > 32_768:
                raise self._error("configuration_invalid")
            return _SearchSettings.model_validate(json.loads(content))
        except (OSError, ValueError, ValidationError):
            raise self._error("configuration_invalid") from None

    def _write(self, value: _SearchSettings) -> None:
        content = value.model_dump(mode="json")
        content["api_key"] = value.api_key.get_secret_value()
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

    @staticmethod
    def _error(code: str) -> HubRuntimeError:
        messages = {
            "revision_conflict": "搜索设置已变化，请刷新后重试。",
            "invalid_request": "搜索设置无效，请检查渠道、结果数、超时和 Key。",
            "configuration_invalid": "搜索设置无法读取，未使用其他渠道代替。",
            "configuration_write_failed": "搜索设置未能保存，原设置未被替换。",
            "api_key_missing": "请先在北辰的搜索渠道中配置 DeepSeek API Key。",
            "authentication_failed": "DeepSeek API Key 无效，请检查北辰的搜索渠道配置。",
            "insufficient_balance": "DeepSeek 账户余额不足。",
            "query_too_long": "DeepSeek 搜索词最多支持 128 个字符，请缩短后重试。",
            "rate_limited": "搜索渠道请求过于频繁，请稍后再试。",
            "timeout": "搜索渠道超时，未切换到其他渠道。",
        }
        return HubRuntimeError(f"hub.search.{code}", messages.get(code, "搜索渠道请求失败，未切换到其他渠道。"))
