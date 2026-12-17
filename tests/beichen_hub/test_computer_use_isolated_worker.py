"""Start only the real, unprovisioned Beichen worker; its health is not a CU grant."""

from __future__ import annotations

import io
import os
import secrets
import subprocess
import sys
from pathlib import Path

from core.beichen_hub.sidecar_protocol import SIDECAR_SESSION_TOKEN_ENV
from .test_sidecar_bootstrap import PROJECT_ROOT, copy_resource_fixture
from .test_sidecar_protocol import decode, encode, hello, request, shutdown


def test_isolated_beichen_worker_starts_with_computer_effects_closed(tmp_path: Path) -> None:
    data = tmp_path / "data"
    resources = copy_resource_fixture(tmp_path / "resources")
    home = tmp_path / "user"
    temp = tmp_path / "temp"
    home.mkdir()
    temp.mkdir()
    token = secrets.token_hex(32)
    environment = {key: os.environ[key] for key in ("SystemRoot", "WINDIR") if key in os.environ}
    environment.update({key: str(home) for key in ("HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA")})
    environment.update(TEMP=str(temp), TMP=str(temp), TMPDIR=str(temp))
    environment[SIDECAR_SESSION_TOKEN_ENV] = token
    result = subprocess.run(
        [sys.executable, "-E", "-s", "-B", "-m", "core.beichen_hub.sidecar", "--supervised-stdio",
         "--worker-mode", "normal", "--data-root", str(data), "--resource-root", str(resources)],
        cwd=PROJECT_ROOT, env=environment, input=encode(
            hello(token), request("cu-isolation-health", operation="system.health"), shutdown(),
        ).getvalue(),
        capture_output=True, timeout=30, check=False,
    )
    assert result.returncode == 0, "isolated worker failed to complete its own process lifecycle"
    frames = decode(io.BytesIO(result.stdout))
    assert frames[0]["type"] == "hello_accepted"
    terminal, = [frame for frame in frames if frame.get("request_id") == "cu-isolation-health" and frame["type"] == "result"]
    status = terminal["payload"]
    assert (status["worker_mode"], status["runtime_state"], status["effects_gate_state"]) == (
        "normal", "awaiting_data", "closed",
    )
