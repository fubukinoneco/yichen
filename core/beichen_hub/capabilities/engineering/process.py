from __future__ import annotations

# Preserve historical monkeypatch surfaces and public result identity.
import os
import signal
import subprocess
import threading
import time

from core.shared.controlled_process import (
    ControlledProcessRunner as _SharedRunner, ControlledProcessError,
    MAX_PROCESS_INPUT_BYTES, ProcessResult,
    PROCESS_FAILED, PROCESS_CANCELLED, PROCESS_TIMEOUT, OUTPUT_LIMIT_EXCEEDED,
)
from ...errors import (
    HubRuntimeError, HUB_ENGINEERING_PROCESS_FAILED, HUB_ENGINEERING_PROCESS_CANCELLED,
    HUB_ENGINEERING_PROCESS_TIMEOUT, HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
)
from .config import EngineeringConfig


class ControlledProcessRunner(_SharedRunner):
    def __init__(self, config: EngineeringConfig) -> None:
        super().__init__(config)

    def run(self, command, **kwargs) -> ProcessResult:
        try:
            return super().run(command, **kwargs)
        except ControlledProcessError as error:
            codes = {
                PROCESS_FAILED: HUB_ENGINEERING_PROCESS_FAILED,
                PROCESS_CANCELLED: HUB_ENGINEERING_PROCESS_CANCELLED,
                PROCESS_TIMEOUT: HUB_ENGINEERING_PROCESS_TIMEOUT,
                OUTPUT_LIMIT_EXCEEDED: HUB_ENGINEERING_OUTPUT_LIMIT_EXCEEDED,
            }
            raise HubRuntimeError(codes[error.code], error.message, details=error.details) from error
