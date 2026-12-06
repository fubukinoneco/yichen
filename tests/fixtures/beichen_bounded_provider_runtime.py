"""Test-process-only composition; never import this into the production host."""
from __future__ import annotations

import json
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from unittest.mock import patch

from core.llm_core import runtime as runtime_module
from core.llm_core.config_store import ConfigStore
from core.llm_core.contracts import (
    ChannelsConfig, DebugConfig, ErrorInfo, Operation, RuntimeConfig,
)
from core.llm_core.remote_call.base import ProviderError
from core.llm_core.remote_call.http_transport import (
    _REQUEST_BUDGET, current_provider_cancellation_check, provider_request_timeout,
)


class FixtureError(RuntimeError):
    """Only fixed, non-secret diagnostics may cross the fixture boundary."""


class ReadOnlySourceStore(ConfigStore):
    def _write_raw_json(self, *args, **kwargs):
        raise FixtureError("fixture.source_write_refused")

    def _write_model(self, *args, **kwargs):
        raise FixtureError("fixture.source_write_refused")

    def copy_template_directory(self, *args, **kwargs):
        raise FixtureError("fixture.source_write_refused")


@dataclass(frozen=True)
class Limits:
    calls: int = 12
    calls_per_run: int = 4
    runs: int = 3
    output_per_call: int = 1000
    output_total: int = 12000
    input_bytes_per_call: int = 120000
    input_bytes_total: int = 320000
    run_seconds: float = 480
    batch_seconds: float = 1200


def _failure(code: str) -> ProviderError:
    return ProviderError(ErrorInfo(code=code, module="FIXTURE", message=code))


class AttemptGuard:
    def __init__(self, manager, channel_id: str, model_id: str, limits: Limits,
                 *, clock=time.monotonic):
        self._execute = manager.execute
        self._clock = clock
        self._lock = threading.Lock()
        self._start = clock()
        self._runs: dict[str, dict] = {}
        self._calls = 0
        self._input_bytes = 0
        self._usage: list[dict] = []
        self._failed = False
        self.route = (channel_id, model_id)
        self.limits = limits
        manager.execute = self.execute
        manager.stream = self.reject_stream

    def reject_stream(self, *args, **kwargs):
        raise _failure("fixture.streaming_refused")

    def execute(self, request, progress=None, resume_state=None, *, cancelled=None, version=None, before_call=None):
        # This is immediately outside the original manager/adapter dispatch.
        if ((request.route.channel_id, request.route.model_id) != self.route
                or (version is not None and version.channel.channel_id != self.route[0])):
            raise _failure("fixture.route_mismatch")
        if request.operation != Operation.CHAT or request.stream or resume_state:
            raise _failure("fixture.request_kind_refused")
        if request.parameters.provider_options:
            raise _failure("fixture.provider_options_refused")
        if any(part.type != "text" for msg in request.input.messages or [] for part in msg.content):
            raise _failure("fixture.media_refused")
        run_id = request.metadata.get("beichen_run_id") or request.trace_id
        if not isinstance(run_id, str) or not run_id or len(run_id) > 160:
            raise _failure("fixture.run_id_missing")
        size = len(json.dumps({"input": request.input.model_dump(mode="json"),
                               "tools": [tool.model_dump(mode="json") for tool in request.tools]},
                              ensure_ascii=False).encode("utf-8"))
        with self._lock:
            now = self._clock()
            if self._failed:
                raise _failure("fixture.batch_stopped")
            run = self._runs.get(run_id)
            if run is None:
                if len(self._runs) >= self.limits.runs:
                    raise _failure("fixture.run_limit")
                run = self._runs[run_id] = {"started": now, "calls": 0}
            remaining = min(self._start + self.limits.batch_seconds - now,
                            run["started"] + self.limits.run_seconds - now)
            if remaining <= 0:
                raise _failure("fixture.deadline")
            if self._calls >= self.limits.calls or run["calls"] >= self.limits.calls_per_run:
                raise _failure("fixture.call_limit")
            if (self._calls + 1) * self.limits.output_per_call > self.limits.output_total:
                raise _failure("fixture.output_reservation_limit")
            if size > self.limits.input_bytes_per_call or self._input_bytes + size > self.limits.input_bytes_total:
                raise _failure("fixture.input_byte_limit")
            self._calls += 1
            run["calls"] += 1
            self._input_bytes += size
        capped = request.model_copy(update={"parameters": request.parameters.model_copy(
            update={"max_tokens": self.limits.output_per_call})})
        upstream = _REQUEST_BUDGET.get()
        if upstream is not None:
            remaining = min(remaining, max(0, upstream.deadline - time.monotonic()))
        upstream_cancelled = current_provider_cancellation_check()

        def cancellation_requested():
            return ((cancelled is not None and cancelled())
                    or (upstream_cancelled is not None and upstream_cancelled()))

        try:
            with provider_request_timeout(
                remaining,
                cancellation_check=cancellation_requested,
                owner_read_deadline=upstream.owner_read_deadline if upstream is not None else False,
                owner_io_timeout=upstream.owner_io_timeout if upstream is not None else None,
                owner_response_limit=upstream.owner_response_limit if upstream is not None else None,
            ):
                result = self._execute(
                    capped, progress=progress, resume_state=None, cancelled=cancellation_requested,
                    version=version, before_call=before_call,
                )
        except BaseException:
            with self._lock:
                self._failed = True
            raise _failure("fixture.provider_failed") from None
        usage = result.usage
        safe_usage = {name: getattr(usage, name, None) for name in
                      ("input_tokens", "output_tokens", "total_tokens")}
        safe_usage = {key: value if isinstance(value, int) and value >= 0 else None
                      for key, value in safe_usage.items()}
        with self._lock:
            self._usage.append(safe_usage)
            if (safe_usage["output_tokens"] is not None
                    and safe_usage["output_tokens"] > self.limits.output_per_call):
                self._failed = True
                raise _failure("fixture.provider_output_cap_exceeded")
        return result

    def snapshot(self):
        with self._lock:
            return {"attempt_reservations": self._calls, "input_bytes": self._input_bytes,
                    "run_count": len(self._runs), "usage": list(self._usage),
                    "stopped": self._failed,
                    "input_accounting": "utf8_bytes_not_billing_token_hard_cap"}


def build_runtime(source_config: Path, owned_root: Path, channel_id: str,
                  model_id: str, limits: Limits = Limits()):
    """Load channels in memory, but keep every runtime write in an owned root."""
    source_config, owned_root = source_config.resolve(), owned_root.resolve()
    if source_config == owned_root or source_config.is_relative_to(owned_root) or owned_root.is_relative_to(source_config):
        raise FixtureError("fixture.roots_overlap")
    try:
        channels = ReadOnlySourceStore(source_config).load_channels()
        channel = next(item for item in channels.channels if item.channel_id == channel_id)
        model = next(item for item in channel.models if item.model_id == model_id)
        if (channel.provider_id != "volcengine" or channel.adapter != "volcengine"
                or not channel.enabled or channel.channel_role != "chat"
                or Operation.CHAT not in model.operations):
            raise FixtureError("fixture.route_refused")
        selected = ChannelsConfig(channels=[channel])
    except BaseException:
        raise FixtureError("fixture.source_or_route_invalid") from None
    config_dir = owned_root / "config" / "llm_core"
    runtime_config = RuntimeConfig.model_validate({
        "worker_threads": 1, "input_queue_size": 8,
        "recovery_snapshot_path": str(owned_root / "llm_recovery.json"),
        "retry": {"max_retries": 0, "max_reconnects": 0,
                  "timeout_seconds": limits.run_seconds, "timeout_is_hard_ceiling": True,
                  "total_timeout_seconds": limits.run_seconds},
        "media": {"artifact_dir": str(owned_root / "artifacts"),
                  "allowed_local_roots": [str(owned_root)]},
    })

    class OwnedStore(ReadOnlySourceStore):
        def __init__(self, path, *, channels_default_available=False, channel_permit_root=None):
            if path != config_dir or channels_default_available is not False or channel_permit_root is not None:
                raise FixtureError("fixture.owned_store_scope_refused")
            super().__init__(config_dir, channels_default_available=False, channel_permit_root=None)

        def load_all(self):
            return runtime_config, self.load_debug(), selected

        def load_runtime(self):
            return runtime_config

        def load_debug(self):
            return DebugConfig(console=False, jsonl_path=None, include_prompt_content=False)

        def load_channels(self):
            return selected

    # Only the dedicated fixture process constructs a core under this patch.
    try:
        with patch.object(runtime_module, "ConfigStore", OwnedStore):
            runtime = runtime_module.LLMCoreRuntime(config_dir)
        guard = AttemptGuard(runtime.manager, channel_id, model_id, limits)
        def reject_restart(*args, **kwargs):
            raise FixtureError("fixture.runtime_restart_refused")
        runtime.reload_repair = reject_restart
        runtime.full_restart = reject_restart
    except BaseException:
        raise FixtureError("fixture.runtime_construct_failed") from None
    return runtime, guard
