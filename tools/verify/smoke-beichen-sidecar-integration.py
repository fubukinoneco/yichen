from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
from queue import Empty, Queue
import secrets
import shutil
import subprocess
import sys
import tempfile
from threading import Thread
import time
from typing import Any
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, urlsplit
from urllib.request import Request, urlopen


ROOT = Path(__file__).resolve().parents[2]
RUNTIME_STATE = ROOT / "runtime_state"
DEFAULT_SIDECAR_BUNDLE = ROOT / "build" / "runtime" / "beichen-sidecar"
PROTOCOL_VERSION = 3
SUPERVISED_BOOTSTRAP_PROTOCOL = "beichen-sidecar-bootstrap.v2"
SUPERVISED_BOOTSTRAP_CONTRACT = "beichen.supervised.v1"
BOOTSTRAP_CONTROL_CONTRACT = "managed-sidecar.bootstrap-control.v1"
REPAIR_CHANNEL_CONTROL_CONTRACT = "beichen.repair-channel-control.v1"
DEFAULT_SUPERVISED_TIMEOUT_SECONDS = 120.0
TRACE = {
    "trace_id": "0123456789abcdef0123456789abcdef",
    "span_id": "0123456789abcdef",
}


class SmokeFailure(RuntimeError):
    pass


class FrameReader:
    def __init__(self, stream: Any) -> None:
        self._lines: Queue[bytes | None] = Queue()
        self._output = bytearray()
        self._thread = Thread(target=self._read, args=(stream,), daemon=True)
        self._thread.start()

    def _read(self, stream: Any) -> None:
        try:
            for line in iter(stream.readline, b""):
                self._output.extend(line)
                self._lines.put(line)
        finally:
            self._lines.put(None)

    def all_output(self) -> bytes:
        self._thread.join(timeout=1)
        return bytes(self._output)

    def next_frame(self, timeout_seconds: float) -> dict[str, Any]:
        try:
            line = self._lines.get(timeout=timeout_seconds)
        except Empty as error:
            raise SmokeFailure("sidecar protocol response timed out") from error
        if line is None:
            raise SmokeFailure("sidecar closed protocol output unexpectedly")
        try:
            value = json.loads(line.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise SmokeFailure("sidecar emitted an invalid UTF-8 JSON frame") from error
        if not isinstance(value, dict):
            raise SmokeFailure("sidecar emitted a non-object protocol frame")
        return value


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Verify the packaged Beichen sidecar conversation and embed paths."
    )
    parser.add_argument("--keep-artifacts", action="store_true")
    parser.add_argument("--timeout-seconds", type=float, default=20.0)
    parser.add_argument(
        "--speech-timeout-seconds",
        type=float,
        default=120.0,
        help="deadline for each packaged local STT/TTS inference",
    )
    parser.add_argument(
        "--supervised-timeout-seconds",
        type=float,
        default=DEFAULT_SUPERVISED_TIMEOUT_SECONDS,
        help="hard deadline for each packaged supervised bootstrap probe",
    )
    parser.add_argument(
        "--sidecar-bundle",
        type=Path,
        default=DEFAULT_SIDECAR_BUNDLE,
        help="packaged sidecar directory; defaults to build/runtime/beichen-sidecar",
    )
    arguments = parser.parse_args()
    if arguments.timeout_seconds <= 0:
        raise SmokeFailure("timeout must be positive")
    if arguments.speech_timeout_seconds <= 0:
        raise SmokeFailure("speech timeout must be positive")
    if arguments.supervised_timeout_seconds <= 0:
        raise SmokeFailure("supervised bootstrap timeout must be positive")
    sidecar_bundle = arguments.sidecar_bundle.resolve()
    require_packaged_sidecar(sidecar_bundle)
    verify_packaged_speech_assets(sidecar_bundle)
    verify_packaged_local_speech_channel(sidecar_bundle)

    RUNTIME_STATE.mkdir(parents=True, exist_ok=True)
    data_root = Path(
        tempfile.mkdtemp(prefix="beichen-sidecar-smoke-", dir=RUNTIME_STATE)
    )
    process: subprocess.Popen[bytes] | None = None
    passed = False
    try:
        verify_supervised_bootstrap(
            data_root / "supervised-normal",
            sidecar_bundle,
            worker_mode="normal",
            timeout_seconds=arguments.supervised_timeout_seconds,
        )
        verify_supervised_bootstrap(
            data_root / "supervised-repair",
            sidecar_bundle,
            worker_mode="repair",
            timeout_seconds=arguments.supervised_timeout_seconds,
        )
        legacy_data_root = data_root / "legacy"
        legacy_data_root.mkdir(parents=True, exist_ok=False)
        verify_packaged_scripts(
            legacy_data_root,
            sidecar_bundle,
            arguments.timeout_seconds,
        )
        verify_packaged_vision_control(
            data_root / "vision-control",
            sidecar_bundle,
            arguments.timeout_seconds,
        )
        enable_packaged_local_speech_for_smoke(legacy_data_root, sidecar_bundle)
        started = start_sidecar(legacy_data_root, sidecar_bundle)
        process = started.process
        assert process.stdin is not None
        assert process.stdout is not None
        reader = FrameReader(process.stdout)
        session_token = started.session_token

        send_frame(
            process,
            {
                "type": "hello",
                "protocol_version": PROTOCOL_VERSION,
                "session_token": session_token,
            },
        )
        hello = reader.next_frame(arguments.timeout_seconds)
        if (
            hello.get("type") != "hello_accepted"
            or hello.get("protocol_version") != PROTOCOL_VERSION
        ):
            raise SmokeFailure("sidecar did not accept protocol version 2")

        send_frame(
            process,
            request_frame("embed-smoke-01", "frontend.embed_info", {}),
        )
        embed = reader.next_frame(arguments.timeout_seconds)
        embed_url = (
            embed.get("payload", {}).get("url")
            if isinstance(embed.get("payload"), dict)
            else None
        )
        if (
            embed.get("type") != "result"
            or embed.get("request_id") != "embed-smoke-01"
            or not isinstance(embed_url, str)
            or not embed_url.startswith("http://127.0.0.1:")
            or "#access_token=" not in embed_url
        ):
            raise SmokeFailure("sidecar frontend embed response is invalid")
        verify_frontend_http(embed_url, arguments.timeout_seconds)

        send_frame(
            process,
            request_frame(
                "conversation-smoke-01",
                "conversation.send",
                {
                    "text": "sidecar integration smoke",
                    "session_id": "smoke-session-01",
                    "actor_id": "smoke-actor-01",
                    "actor_name": "Smoke User",
                    "workspace_id": "smoke-workspace-01",
                    "activity_context": {
                        "projection": {
                            "surface": {
                                "surface_id": "desktop:personal",
                                "title": "Personal desktop",
                            }
                        },
                        "authorized_objects": [],
                    },
                },
            ),
        )
        verify_unconfigured_conversation(reader, arguments.timeout_seconds)
        verify_local_speech(
            process,
            reader,
            legacy_data_root,
            arguments.timeout_seconds,
            arguments.speech_timeout_seconds,
        )

        send_frame(
            process,
            {"type": "shutdown", "protocol_version": PROTOCOL_VERSION},
        )
        assert process.stdin is not None
        process.stdin.close()
        process.wait(timeout=arguments.timeout_seconds)
        stdout = reader.all_output()
        assert process.stderr is not None
        stderr = process.stderr.read()
        if process.returncode != 0:
            raise SmokeFailure("sidecar did not shut down cleanly")
        if (
            session_token.encode("ascii") in stdout
            or session_token.encode("ascii") in stderr
        ):
            raise SmokeFailure("sidecar leaked its session token")
        if stderr.strip():
            raise SmokeFailure("sidecar wrote unexpected stderr output")
        passed = True
        print(
            "Packaged Beichen sidecar supervised normal/repair bootstrap, "
            "packaged vision-control, speech-only channel, fail-closed "
            "conversation, local speech, "
            "and frontend embed smoke passed."
        )
        return 0
    finally:
        stop_process(process)
        if passed and not arguments.keep_artifacts:
            remove_smoke_root(data_root)
        elif data_root.exists():
            print(f"Beichen sidecar smoke artifacts retained at {data_root}")


def require_packaged_sidecar(sidecar_bundle: Path) -> None:
    for path in (sidecar_bundle / "beichen-sidecar.exe", sidecar_bundle / "_internal"):
        if not path.exists():
            raise SmokeFailure(
                f"packaged Beichen sidecar is unavailable: {sidecar_bundle}"
            )


def verify_packaged_vision_control(
    data_root: Path,
    sidecar_bundle: Path,
    timeout_seconds: float,
) -> None:
    data_root.mkdir(parents=True, exist_ok=False)
    executable = sidecar_bundle / "beichen-sidecar.exe"
    resource_root = sidecar_bundle / "_internal"
    environment = os.environ.copy()
    environment["PATH"] = ""
    completed = subprocess.run(
        [
            str(executable),
            "--vision-control-utility",
            "quick-capture",
            "--data-root",
            str(data_root),
            "--resource-root",
            str(resource_root),
            "--list-targets",
        ],
        cwd=data_root,
        env=environment,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout_seconds,
        check=False,
    )
    if completed.returncode != 0:
        raise SmokeFailure("packaged vision-control target enumeration failed")
    try:
        catalog = json.loads(completed.stdout.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise SmokeFailure("packaged vision-control target catalog is invalid") from error
    displays = catalog.get("displays") if isinstance(catalog, dict) else None
    windows = catalog.get("windows") if isinstance(catalog, dict) else None
    if (
        not isinstance(displays, list)
        or not displays
        or not isinstance(windows, list)
        or completed.stderr.strip()
    ):
        raise SmokeFailure("packaged vision-control target catalog is unavailable")


def verify_packaged_local_speech_channel(sidecar_bundle: Path) -> None:
    config_path = (
        sidecar_bundle
        / "_internal"
        / "core"
        / "llm_core"
        / "config"
        / "channels.json"
    )
    try:
        payload = json.loads(config_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise SmokeFailure("packaged channel catalog is unavailable") from error
    channels = payload.get("channels") if isinstance(payload, dict) else None
    if not isinstance(channels, list):
        raise SmokeFailure("packaged channel catalog is invalid")
    local_channels = {
        channel.get("channel_id"): channel
        for channel in channels
        if isinstance(channel, dict)
        and channel.get("channel_id") in {"local_stt", "local_tts"}
    }
    if len(local_channels) != 2:
        raise SmokeFailure("packaged local speech channel is unavailable")
    for local_channel in local_channels.values():
        if (
            not isinstance(local_channel, dict)
            or local_channel.get("provider_id") != "local"
            or local_channel.get("adapter") != "local_placeholder"
            or local_channel.get("enabled") is not False
        ):
            raise SmokeFailure("packaged local speech channel is unavailable")
    models = [
        *local_channels["local_stt"].get("models", []),
        *local_channels["local_tts"].get("models", []),
    ]
    if not isinstance(models, list):
        raise SmokeFailure("packaged local speech channel model catalog is invalid")
    expected_operations = {
        "sensevoice_zh_int8": ["speech_to_text"],
        "vits_aishell3_zh_int8": ["text_to_speech"],
    }
    actual_operations = {
        model.get("model_id"): model.get("operations")
        for model in models
        if isinstance(model, dict) and isinstance(model.get("model_id"), str)
    }
    if actual_operations != expected_operations:
        raise SmokeFailure(
            "packaged local channel must contain only the managed STT and TTS models"
        )


def enable_packaged_local_speech_for_smoke(
    data_root: Path,
    sidecar_bundle: Path,
) -> None:
    """Materialize the packaged LLM config with local STT/TTS enabled for the smoke round-trip."""
    packaged_config = sidecar_bundle / "_internal" / "core" / "llm_core" / "config"
    target_config = data_root / "config" / "llm_core"
    if not packaged_config.is_dir():
        raise SmokeFailure("packaged LLM core config directory is unavailable")
    shutil.copytree(packaged_config, target_config, dirs_exist_ok=True)
    channels_path = target_config / "channels.json"
    payload = json.loads(channels_path.read_text(encoding="utf-8"))
    channels = payload.get("channels")
    if not isinstance(channels, list):
        raise SmokeFailure("packaged LLM channel catalog is invalid")
    changed = False
    for channel in channels:
        if isinstance(channel, dict) and channel.get("channel_id") in {
            "local_stt",
            "local_tts",
        }:
            channel["enabled"] = True
            changed = True
    if not changed:
        raise SmokeFailure("packaged local speech channels are unavailable")
    channels_path.write_text(
        json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def verify_packaged_speech_assets(sidecar_bundle: Path) -> None:
    deploy_root = sidecar_bundle / "_internal" / "core" / "llm_core" / "local_deploy"
    manifest_path = deploy_root / "speech_models.json"
    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise SmokeFailure("packaged local speech manifest is unavailable") from error
    notice = manifest.get("third_party_notice")
    if not isinstance(notice, dict):
        raise SmokeFailure("packaged local speech license notice metadata is invalid")
    verify_packaged_speech_asset(
        deploy_root,
        notice,
        "local speech license notice",
    )
    models = manifest.get("models")
    if not isinstance(models, list) or not models:
        raise SmokeFailure("packaged local speech manifest has no models")
    model_root = deploy_root / "models"
    for model in models:
        if not isinstance(model, dict):
            raise SmokeFailure("packaged local speech model entry is invalid")
        directory = model.get("directory")
        files = model.get("files")
        if not isinstance(directory, str) or not isinstance(files, list):
            raise SmokeFailure("packaged local speech model entry is incomplete")
        for expected in files:
            if not isinstance(expected, dict):
                raise SmokeFailure("packaged local speech file entry is invalid")
            verify_packaged_speech_asset(
                model_root / directory,
                expected,
                "local speech model file",
            )


def verify_packaged_speech_asset(
    root: Path,
    expected: dict[str, Any],
    label: str,
) -> None:
    relative = expected.get("path")
    size = expected.get("size")
    digest = expected.get("sha256")
    if (
        not isinstance(relative, str)
        or not relative
        or not isinstance(size, int)
        or isinstance(size, bool)
        or size < 0
        or not isinstance(digest, str)
        or len(digest) != 64
    ):
        raise SmokeFailure(f"packaged {label} metadata is invalid")
    relative_path = Path(relative)
    if relative_path.is_absolute() or any(
        part in {"", ".", ".."} for part in relative_path.parts
    ):
        raise SmokeFailure(f"packaged {label} path is invalid")
    asset_root = root.resolve()
    target = (asset_root / relative_path).resolve()
    if asset_root not in target.parents:
        raise SmokeFailure(f"packaged {label} escaped its resource root")
    if not target.is_file() or target.stat().st_size != size:
        raise SmokeFailure(f"packaged {label} is invalid: {target}")
    digest_state = hashlib.sha256()
    with target.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            digest_state.update(chunk)
    actual = digest_state.hexdigest()
    if not secrets.compare_digest(actual, digest.lower()):
        raise SmokeFailure(f"packaged {label} checksum failed: {target}")


def verify_packaged_scripts(
    data_root: Path,
    sidecar_bundle: Path,
    timeout_seconds: float,
) -> None:
    result = subprocess.run(
        [
            str(sidecar_bundle / "beichen-sidecar.exe"),
            "--verify-packaged-scripts",
            "--data-root",
            str(data_root),
            "--resource-root",
            str(sidecar_bundle / "_internal"),
        ],
        capture_output=True,
        timeout=timeout_seconds,
        check=False,
        env=clean_sidecar_environment(),
    )
    try:
        payload = json.loads(result.stdout.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise SmokeFailure(
            "packaged sidecar script verification returned invalid JSON"
        ) from error
    if (
        result.returncode != 0
        or result.stderr.strip()
        or payload.get("status") != "ready"
        or not isinstance(payload.get("protocols"), int)
        or not isinstance(payload.get("script_nodes"), int)
        or not isinstance(payload.get("script_modules"), int)
        or payload["protocols"] < 1
        or payload["script_nodes"] < 1
        or payload["script_modules"] < 1
    ):
        raise SmokeFailure("packaged sidecar SCRIPT modules are unavailable")


def verify_frontend_http(embed_url: str, timeout_seconds: float) -> None:
    parsed = urlsplit(embed_url)
    token_values = parse_qs(parsed.fragment).get("access_token", [])
    if len(token_values) != 1:
        raise SmokeFailure("sidecar frontend embed token is unavailable")
    origin = f"{parsed.scheme}://{parsed.netloc}"
    try:
        with urlopen(embed_url, timeout=timeout_seconds) as response:
            content_type = response.headers.get_content_type()
            body = response.read(512 * 1024)
            if response.status != 200 or content_type != "text/html" or not body:
                raise SmokeFailure("sidecar frontend page response is invalid")
        request = Request(
            f"{origin}/api/settings",
            headers={"X-Yichen-Embed-Token": token_values[0]},
        )
        with urlopen(request, timeout=timeout_seconds) as response:
            payload = json.loads(response.read().decode("utf-8"))
            if (
                response.status != 200
                or not isinstance(payload, dict)
                or not isinstance(payload.get("routes"), list)
            ):
                raise SmokeFailure("sidecar frontend API response is invalid")
    except (
        HTTPError,
        URLError,
        OSError,
        UnicodeDecodeError,
        json.JSONDecodeError,
    ) as error:
        raise SmokeFailure("sidecar frontend loopback server is unreachable") from error


@dataclass(frozen=True)
class StartedSidecar:
    process: subprocess.Popen[bytes]
    session_token: str


def verify_supervised_bootstrap(
    data_root: Path,
    sidecar_bundle: Path,
    *,
    worker_mode: str,
    timeout_seconds: float,
) -> None:
    if worker_mode not in {"normal", "repair"}:
        raise SmokeFailure("supervised bootstrap worker mode is invalid")
    data_root.mkdir(parents=True, exist_ok=False)
    incident_id = "candidate-repair-incident" if worker_mode == "repair" else None
    native_owner = "candidate-normal-owner" if worker_mode == "normal" else None
    data_generation = (
        "candidate-repair-generation"
        if worker_mode == "repair"
        else "candidate-normal-generation"
    )
    write_supervised_marker(
        data_root,
        worker_mode=worker_mode,
        data_generation=data_generation,
        incident_id=incident_id,
    )

    deadline = time.monotonic() + timeout_seconds
    started = start_supervised_sidecar(
        data_root,
        sidecar_bundle,
        worker_mode=worker_mode,
        incident_id=incident_id,
    )
    process = started.process
    reader: FrameReader | None = None
    try:
        assert process.stdout is not None
        reader = FrameReader(process.stdout)
        send_frame(
            process,
            {
                "type": "hello",
                "protocol_version": PROTOCOL_VERSION,
                "session_token": started.session_token,
            },
        )
        hello = reader.next_frame(remaining_seconds(deadline))
        if (
            hello.get("type") != "hello_accepted"
            or hello.get("protocol_version") != PROTOCOL_VERSION
        ):
            raise SmokeFailure(
                f"packaged {worker_mode} supervised sidecar rejected authentication"
            )

        initial = supervised_request_result(
            process,
            reader,
            f"supervised-{worker_mode}-health-initial",
            "system.health",
            {},
            deadline,
        )
        validate_supervised_health(
            initial,
            worker_mode=worker_mode,
            runtime_state="awaiting_data",
        )
        initial_progress = initial.get("progress_sequence")
        if not isinstance(initial_progress, int) or isinstance(initial_progress, bool):
            raise SmokeFailure("supervised bootstrap returned invalid initial progress")

        begin = supervised_request_result(
            process,
            reader,
            f"supervised-{worker_mode}-begin-load",
            "system.bootstrap_control",
            {
                "contract": BOOTSTRAP_CONTROL_CONTRACT,
                "command": "begin_load",
                "worker_generation": 1,
                "data_generation": data_generation,
                "receipt_sha256": "a" * 64,
                **({"native_owner_person_id": native_owner} if native_owner else {}),
            },
            deadline,
        )
        validate_bootstrap_ack(begin, command="begin_load", runtime_state="loading")

        awaiting_grant = poll_supervised_state(
            process,
            reader,
            worker_mode=worker_mode,
            data_generation=data_generation,
            runtime_state="awaiting_grant",
            request_prefix=f"supervised-{worker_mode}-awaiting-grant",
            deadline=deadline,
        )
        progress = awaiting_grant.get("progress_sequence")
        if (
            not isinstance(progress, int)
            or isinstance(progress, bool)
            or progress <= initial_progress
        ):
            raise SmokeFailure("supervised bootstrap made no observable causal progress")

        grant = supervised_request_result(
            process,
            reader,
            f"supervised-{worker_mode}-grant-effects",
            "system.bootstrap_control",
            {
                "contract": BOOTSTRAP_CONTROL_CONTRACT,
                "command": "grant_effects",
                "worker_generation": 1,
                "receipt_sha256": "b" * 64,
            },
            deadline,
        )
        validate_bootstrap_ack(grant, command="grant_effects", runtime_state="activating")

        poll_supervised_state(
            process,
            reader,
            worker_mode=worker_mode,
            data_generation=data_generation,
            runtime_state="ready",
            request_prefix=f"supervised-{worker_mode}-ready",
            deadline=deadline,
        )
        if worker_mode == "repair":
            verify_repair_channel_reachability(process, reader, deadline)
        elif native_owner is not None:
            for view in ("overview", "tools", "mcp", "skills"):
                response = supervised_request_result(
                    process, reader, f"supervised-sequence-{view}", "settings.sequence.monitoring.read",
                    {"owner_person_id": native_owner, "selection": {"harness": "beichen", "view": view,
                                                                    "offset": 0, "expected": None}},
                    deadline, max_output_bytes=4_194_304,
                )
                if response.get("view") != view or response.get("harness") != "beichen":
                    raise SmokeFailure("packaged Sequence monitoring did not return the selected owner view")

        send_frame(
            process,
            {"type": "shutdown", "protocol_version": PROTOCOL_VERSION},
        )
        assert process.stdin is not None
        process.stdin.close()
        process.wait(timeout=remaining_seconds(deadline))
        stdout = reader.all_output()
        assert process.stderr is not None
        stderr = process.stderr.read()
        if process.returncode != 0:
            raise SmokeFailure(
                f"packaged {worker_mode} supervised sidecar did not shut down cleanly"
            )
        token = started.session_token.encode("ascii")
        if token in stdout or token in stderr:
            raise SmokeFailure(
                f"packaged {worker_mode} supervised sidecar leaked its session token"
            )
        if stderr.strip():
            raise SmokeFailure(
                f"packaged {worker_mode} supervised sidecar wrote unexpected stderr"
            )
    except subprocess.TimeoutExpired as error:
        raise SmokeFailure(
            f"packaged {worker_mode} supervised bootstrap exceeded its hard timeout"
        ) from error
    finally:
        stop_process(process)


def write_supervised_marker(
    data_root: Path,
    *,
    worker_mode: str,
    data_generation: str,
    incident_id: str | None,
) -> None:
    marker: dict[str, object] = {
        "schema_version": 1,
        "generation_kind": "repair" if worker_mode == "repair" else "first_profile",
        "owner_digest": ("1" if worker_mode == "repair" else "0") * 64,
        "origin_role": "candidate_probe",
        "origin_transaction_id": f"candidate-{worker_mode}-transaction",
    }
    if worker_mode == "repair":
        marker["repair_generation"] = data_generation
        marker["incident_id"] = incident_id
        marker_name = ".yichen-repair-shell.v1"
    else:
        marker["generation_id"] = data_generation
        marker_name = ".yichen-generation.v1"
    (data_root / marker_name).write_text(
        json.dumps(marker, ensure_ascii=True, sort_keys=True, separators=(",", ":")),
        encoding="utf-8",
    )


def start_supervised_sidecar(
    data_root: Path,
    sidecar_bundle: Path,
    *,
    worker_mode: str,
    incident_id: str | None,
) -> StartedSidecar:
    session_token = secrets.token_hex(32)
    environment = clean_sidecar_environment()
    environment["YICHEN_SIDECAR_SESSION_TOKEN"] = session_token
    command = [
        str(sidecar_bundle / "beichen-sidecar.exe"),
        "--supervised-stdio",
        "--data-root",
        str(data_root),
        "--resource-root",
        str(sidecar_bundle / "_internal"),
        "--worker-mode",
        worker_mode,
    ]
    if incident_id is not None:
        command.extend(["--incident-id", incident_id])
    process = subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=environment,
    )
    return StartedSidecar(process=process, session_token=session_token)


def supervised_request_result(
    process: subprocess.Popen[bytes],
    reader: FrameReader,
    request_id: str,
    operation: str,
    payload: dict[str, Any],
    deadline: float,
    *,
    max_output_bytes: int = 4096,
) -> dict[str, Any]:
    request = request_frame(request_id, operation, payload)
    request["max_output_bytes"] = max_output_bytes
    send_frame(process, request)
    while True:
        frame = reader.next_frame(remaining_seconds(deadline))
        if frame.get("type") == "host_request":
            reject_host_request(process, frame)
            continue
        if frame.get("request_id") != request_id:
            continue
        if frame.get("type") == "failure":
            raise SmokeFailure(
                f"packaged supervised sidecar rejected {operation}: "
                f"{frame.get('code', 'unknown')}"
            )
        response = frame.get("payload")
        if frame.get("type") != "result" or not isinstance(response, dict):
            raise SmokeFailure(
                f"packaged supervised sidecar returned an invalid {operation} result"
            )
        return response


def poll_supervised_state(
    process: subprocess.Popen[bytes],
    reader: FrameReader,
    *,
    worker_mode: str,
    data_generation: str,
    runtime_state: str,
    request_prefix: str,
    deadline: float,
) -> dict[str, Any]:
    sequence = 0
    while True:
        sequence += 1
        health = supervised_request_result(
            process,
            reader,
            f"{request_prefix}-{sequence}",
            "system.health",
            {},
            deadline,
        )
        state = health.get("runtime_state")
        if state == runtime_state:
            validate_supervised_health(
                health,
                worker_mode=worker_mode,
                runtime_state=runtime_state,
                data_generation=data_generation,
            )
            return health
        if state in {"start_failed", "stopping", "stopped"}:
            raise SmokeFailure(
                f"packaged {worker_mode} supervised bootstrap entered {state}: "
                f"{health.get('diagnostic_code', 'unknown')}"
            )
        time.sleep(min(0.05, remaining_seconds(deadline)))


def validate_supervised_health(
    health: dict[str, Any],
    *,
    worker_mode: str,
    runtime_state: str,
    data_generation: str | None = None,
) -> None:
    expected_status = "ready" if runtime_state == "ready" else "core_ready"
    if (
        health.get("protocol") != SUPERVISED_BOOTSTRAP_PROTOCOL
        or health.get("bootstrap_contract") != SUPERVISED_BOOTSTRAP_CONTRACT
        or health.get("worker_mode") != worker_mode
        or health.get("runtime_state") != runtime_state
        or health.get("status") != expected_status
        or not isinstance(health.get("stage"), str)
        or not health["stage"]
    ):
        raise SmokeFailure(
            f"packaged {worker_mode} supervised health contract is invalid"
        )
    if data_generation is not None and (
        health.get("worker_generation") != 1
        or health.get("data_generation") != data_generation
    ):
        raise SmokeFailure(
            f"packaged {worker_mode} supervised generation binding is invalid"
        )
    if runtime_state == "ready" and (
        health.get("effects_gate_state") != "open"
        or health.get("effects_gate_enforced") is not True
        or health.get("diagnostic_code") is not None
    ):
        raise SmokeFailure(
            f"packaged {worker_mode} supervised effects grant is invalid"
        )


def validate_bootstrap_ack(
    response: dict[str, Any],
    *,
    command: str,
    runtime_state: str,
) -> None:
    if response != {
        "contract": BOOTSTRAP_CONTROL_CONTRACT,
        "accepted": True,
        "command": command,
        "worker_generation": 1,
        "runtime_state": runtime_state,
    }:
        raise SmokeFailure(f"supervised bootstrap returned an invalid {command} ack")


def verify_repair_channel_reachability(
    process: subprocess.Popen[bytes],
    reader: FrameReader,
    deadline: float,
) -> None:
    catalog = supervised_request_result(
        process,
        reader,
        "supervised-repair-catalog",
        "system.repair_channel_control",
        {
            "contract": REPAIR_CHANNEL_CONTROL_CONTRACT,
            "command": "catalog",
        },
        deadline,
    )
    if (
        catalog.get("contract") != REPAIR_CHANNEL_CONTROL_CONTRACT
        or catalog.get("status") != "ready"
        or catalog.get("diagnostic_code") is not None
        or not isinstance(catalog.get("conversation_available"), bool)
        or not isinstance(catalog.get("templates"), list)
        or not catalog["templates"]
    ):
        raise SmokeFailure("packaged repair channel catalog is not reachable")


def remaining_seconds(deadline: float) -> float:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise SmokeFailure("packaged supervised bootstrap exceeded its hard timeout")
    return remaining


def start_sidecar(data_root: Path, sidecar_bundle: Path) -> StartedSidecar:
    session_token = secrets.token_hex(32)
    environment = clean_sidecar_environment()
    environment["YICHEN_SIDECAR_SESSION_TOKEN"] = session_token
    process = subprocess.Popen(
        [
            str(sidecar_bundle / "beichen-sidecar.exe"),
            "--stdio",
            "--data-root",
            str(data_root),
            "--resource-root",
            str(sidecar_bundle / "_internal"),
        ],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        env=environment,
    )
    return StartedSidecar(process=process, session_token=session_token)


def clean_sidecar_environment() -> dict[str, str]:
    environment = os.environ.copy()
    environment.pop("PYTHONHOME", None)
    environment.pop("PYTHONPATH", None)
    return environment


def request_frame(
    request_id: str, operation: str, payload: dict[str, Any]
) -> dict[str, Any]:
    return {
        "type": "request",
        "protocol_version": PROTOCOL_VERSION,
        "request_id": request_id,
        "operation": operation,
        "trace": TRACE,
        "payload": payload,
        "max_output_bytes": 4096,
    }


def send_frame(process: subprocess.Popen[bytes], frame: dict[str, Any]) -> None:
    if process.stdin is None:
        raise SmokeFailure("sidecar input pipe is unavailable")
    process.stdin.write(
        json.dumps(frame, separators=(",", ":")).encode("utf-8") + b"\n"
    )
    process.stdin.flush()


def reject_host_request(
    process: subprocess.Popen[bytes], frame: dict[str, Any]
) -> None:
    gateway_request_id = frame.get("gateway_request_id")
    if not isinstance(gateway_request_id, str):
        raise SmokeFailure("sidecar emitted an invalid host request")
    send_frame(
        process,
        {
            "type": "host_failure",
            "protocol_version": PROTOCOL_VERSION,
            "gateway_request_id": gateway_request_id,
            "code": "sidecar.host_gateway_unavailable",
        },
    )


def verify_unconfigured_conversation(
    reader: FrameReader, timeout_seconds: float
) -> None:
    while True:
        frame = reader.next_frame(timeout_seconds)
        if frame.get("request_id") != "conversation-smoke-01":
            continue
        if (
            frame.get("type") != "failure"
            or frame.get("code") != "beichen.model_route_unavailable"
            or frame.get("retryable") is not False
        ):
            raise SmokeFailure(
                "sidecar did not fail closed for an unconfigured model catalog"
            )
        return


def verify_local_speech(
    process: subprocess.Popen[bytes],
    reader: FrameReader,
    data_root: Path,
    protocol_timeout_seconds: float,
    inference_timeout_seconds: float,
) -> None:
    tts_job = ("speech-smoke-job", "tts")
    request_result(
        process,
        reader,
        "speech-submit-tts",
        "llm.submit",
        {
            "job_id": tts_job[0],
            "step_id": tts_job[1],
            "channel_id": "local_tts",
            "model_id": "vits_aishell3_zh_int8",
            "operation": "text_to_speech",
            "input": {"text": "你好，这里是易辰北辰中枢本地语音测试。"},
            "parameters": {"voice": "speaker-66", "audio_format": "wav"},
        },
        protocol_timeout_seconds,
    )
    tts_output = poll_llm_job(
        process,
        reader,
        tts_job,
        "speech-poll-tts",
        protocol_timeout_seconds,
        inference_timeout_seconds,
    )
    artifacts = tts_output.get("artifacts")
    if not isinstance(artifacts, list) or len(artifacts) != 1:
        raise SmokeFailure("packaged local TTS did not return one audio artifact")
    artifact = artifacts[0]
    if not isinstance(artifact, dict) or artifact.get("media_type") != "audio":
        raise SmokeFailure("packaged local TTS artifact is invalid")
    wav_path = controlled_local_artifact_path(artifact, data_root)
    with wav_path.open("rb") as source:
        header = source.read(12)
    if wav_path.stat().st_size <= 44 or header[:4] != b"RIFF" or header[8:] != b"WAVE":
        raise SmokeFailure("packaged local TTS did not produce a valid WAV file")

    stt_job = ("speech-smoke-job", "stt")
    request_result(
        process,
        reader,
        "speech-submit-stt",
        "llm.submit",
        {
            "job_id": stt_job[0],
            "step_id": stt_job[1],
            "channel_id": "local_stt",
            "model_id": "sensevoice_zh_int8",
            "operation": "speech_to_text",
            "input": {"media": artifact},
            "parameters": {},
        },
        protocol_timeout_seconds,
    )
    stt_output = poll_llm_job(
        process,
        reader,
        stt_job,
        "speech-poll-stt",
        protocol_timeout_seconds,
        inference_timeout_seconds,
    )
    data = stt_output.get("data")
    transcript = data.get("text") if isinstance(data, dict) else None
    if not isinstance(transcript, str) or len(transcript.strip()) < 2:
        raise SmokeFailure("packaged local STT returned no usable transcript")


def request_result(
    process: subprocess.Popen[bytes],
    reader: FrameReader,
    request_id: str,
    operation: str,
    payload: dict[str, Any],
    timeout_seconds: float,
) -> dict[str, Any]:
    send_frame(process, request_frame(request_id, operation, payload))
    while True:
        frame = reader.next_frame(timeout_seconds)
        if frame.get("type") == "host_request":
            reject_host_request(process, frame)
            continue
        if frame.get("request_id") != request_id:
            continue
        if frame.get("type") == "failure":
            raise SmokeFailure(
                f"sidecar rejected {operation}: {frame.get('code', 'unknown')}"
            )
        response = frame.get("payload")
        if frame.get("type") != "result" or not isinstance(response, dict):
            raise SmokeFailure(f"sidecar returned an invalid {operation} result")
        return response


def poll_llm_job(
    process: subprocess.Popen[bytes],
    reader: FrameReader,
    job: tuple[str, str],
    request_prefix: str,
    protocol_timeout_seconds: float,
    inference_timeout_seconds: float,
) -> dict[str, Any]:
    deadline = time.monotonic() + inference_timeout_seconds
    sequence = 0
    while time.monotonic() < deadline:
        sequence += 1
        response = request_result(
            process,
            reader,
            f"{request_prefix}-{sequence}",
            "llm.poll",
            {"job_id": job[0], "step_id": job[1]},
            min(protocol_timeout_seconds, max(0.1, deadline - time.monotonic())),
        )
        state = response.get("state")
        if state == "pending":
            time.sleep(0.05)
            continue
        if state != "succeeded" or not isinstance(response.get("output"), dict):
            raise SmokeFailure(f"packaged local speech job failed: {response}")
        return response["output"]
    raise SmokeFailure("packaged local speech inference timed out")


def controlled_local_artifact_path(
    artifact: dict[str, Any],
    data_root: Path,
) -> Path:
    sources = artifact.get("sources")
    if not isinstance(sources, list):
        raise SmokeFailure("packaged local TTS artifact has no sources")
    source = next(
        (
            item
            for item in sources
            if isinstance(item, dict) and item.get("kind") == "local_path"
        ),
        None,
    )
    value = source.get("value") if isinstance(source, dict) else None
    if not isinstance(value, str):
        raise SmokeFailure("packaged local TTS artifact has no local source")
    path = Path(value).resolve(strict=True)
    controlled_root = data_root.resolve()
    if not path.is_file() or controlled_root not in path.parents:
        raise SmokeFailure("packaged local TTS artifact escaped the smoke data root")
    return path


def stop_process(process: subprocess.Popen[bytes] | None) -> None:
    if process is None or process.poll() is not None:
        return
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)


def remove_smoke_root(data_root: Path) -> None:
    runtime_root = RUNTIME_STATE.resolve()
    target = data_root.resolve()
    if target == runtime_root or runtime_root not in target.parents:
        raise SmokeFailure("refusing to remove a path outside runtime_state")
    shutil.rmtree(target)


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (SmokeFailure, subprocess.SubprocessError) as error:
        print(f"FAIL: {error}", file=sys.stderr)
        raise SystemExit(1)
