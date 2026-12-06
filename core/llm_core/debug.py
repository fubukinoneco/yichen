from __future__ import annotations

import json
import logging
import re
import threading
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Literal

from pydantic import BaseModel, Field

from .contracts import DebugConfig


ERROR_CODES = {
    "MSG-001": "消息格式无效",
    "MSG-002": "请求能力不受支持",
    "CONFIG-001": "配置加载失败",
    "CONFIG-002": "配置保存失败",
    "MANAGER-001": "渠道不存在或未启用",
    "MANAGER-002": "模型不存在",
    "MANAGER-003": "模型不支持请求操作",
    "QUEUE-001": "输入队列已满",
    "QUEUE-002": "任务调度失败",
    "QUEUE-003": "任务执行超时",
    "REMOTE-001": "远程认证失败",
    "REMOTE-002": "远程请求参数错误",
    "REMOTE-003": "远程服务限流",
    "REMOTE-004": "远程服务错误",
    "REMOTE-005": "远程连接失败",
    "REMOTE-006": "远程响应格式错误",
    "LOCAL-001": "本地模型未加载",
    "LOCAL-002": "本地模型执行失败",
    "RETRY-001": "重试次数耗尽",
    "HEALTH-001": "LLM 核心状态异常",
    "REPAIR-001": "重载修复失败",
    "REPAIR-002": "完全重启失败",
}

LEVEL_ZH = {
    "DEBUG": "调试",
    "INFO": "信息",
    "WARNING": "警告",
    "ERROR": "错误",
    "CRITICAL": "严重错误",
}

SENSITIVE_KEYS = {
    "api_key",
    "apikey",
    "access_token",
    "auth_token",
    "authorization",
    "client_secret",
    "password",
    "secret",
    "base64",
    "file_data",
    "image_base64",
    "audio_base64",
}


class DebugEvent(BaseModel):
    timestamp: datetime = Field(default_factory=lambda: datetime.now(timezone.utc))
    module: str
    code: str
    level: Literal["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"]
    description: str
    task_id: str | None = None
    request_id: str | None = None
    trace_id: str | None = None
    channel_id: str | None = None
    model_id: str | None = None
    retryable: bool = False
    details: dict[str, Any] = Field(default_factory=dict)

    def human(self) -> str:
        return f"{self.module.upper()}模块 {self.code} {LEVEL_ZH[self.level]}：{self.description}"


def redact(value: Any, *, include_prompt_content: bool = False) -> Any:
    if isinstance(value, dict):
        result: dict[str, Any] = {}
        for key, item in value.items():
            lowered = key.lower()
            if (
                lowered in SENSITIVE_KEYS
                or lowered == "token"
                or lowered.endswith("_token")
                or lowered.endswith("_secret")
            ):
                result[key] = "***"
            elif not include_prompt_content and lowered in {"prompt", "text", "content", "messages"}:
                result[key] = "<content omitted>"
            else:
                result[key] = redact(item, include_prompt_content=include_prompt_content)
        return result
    if isinstance(value, list):
        return [redact(item, include_prompt_content=include_prompt_content) for item in value]
    if isinstance(value, str):
        value = re.sub(r"Bearer\s+\S+", "Bearer ***", value, flags=re.IGNORECASE)
        value = re.sub(
            r"(api[\s_-]*key\s*:\s*)\*+[A-Za-z0-9_-]+",
            r"\1***",
            value,
            flags=re.IGNORECASE,
        )
        value = re.sub(r"\bsk-[A-Za-z0-9_-]{8,}\b", "sk-***", value)
        if len(value) > 256 and re.fullmatch(r"[A-Za-z0-9+/=\s]+", value):
            return "<large encoded content omitted>"
    return value


class DebugLogger:
    def __init__(self, config: DebugConfig) -> None:
        self.config = config
        self._lock = threading.Lock()
        self._logger = logging.getLogger("yichen.llm_core")
        self._logger.setLevel(getattr(logging, config.level))
        if config.console and not self._logger.handlers:
            handler = logging.StreamHandler()
            handler.setFormatter(logging.Formatter("%(message)s"))
            self._logger.addHandler(handler)

    def emit(self, event: DebugEvent) -> None:
        clean = event.model_copy(
            update={
                "description": redact(
                    event.description,
                    include_prompt_content=self.config.include_prompt_content,
                ),
                "details": redact(
                    event.details,
                    include_prompt_content=self.config.include_prompt_content,
                )
            }
        )
        if (
            self.config.console
            and getattr(logging, clean.level) >= getattr(logging, self.config.level)
        ):
            self._logger.log(getattr(logging, clean.level), clean.human())
        if self.config.jsonl_path:
            path = Path(self.config.jsonl_path)
            path.parent.mkdir(parents=True, exist_ok=True)
            line = json.dumps(clean.model_dump(mode="json"), ensure_ascii=False)
            with self._lock:
                with path.open("a", encoding="utf-8") as handle:
                    handle.write(line + "\n")
