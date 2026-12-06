"""Test-process-only provider configuration; never import into a production host."""
from __future__ import annotations

import argparse
import json
import re
import stat
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Sequence

from pydantic import SecretStr

from core.llm_core.artifacts import ArtifactManager
from core.llm_core.contracts import ChannelsConfig, Operation, RuntimeConfig
from core.llm_core.remote_call.providers.volcengine.adapter import VolcengineAdapter
from core.yichen_llm_workbench.v2.config import (
    RoleModelDefaults, WorkbenchV2Settings, read_json_object, validate_json_value,
)
from core.yichen_llm_workbench.v2.control_settings import WorkbenchV2SettingsStore
from core.yichen_llm_workbench.v2.contracts import canonical_sha256
from core.yichen_llm_workbench.v2.credential_store import CredentialStore
from core.yichen_llm_workbench.v2.provider_management import (
    ProviderCatalogApplyRequest, ProviderCatalogAuthority,
    ProviderCatalogPutChannelMutation, ProviderChannelDraft,
    provider_catalog_request_sha256, provider_model_option_ref,
)
from core.yichen_llm_workbench.v2.web_management import WebManagementAuthority
from tests.fixtures.beichen_bounded_provider_runtime import ReadOnlySourceStore


SCHEMA = "component-consumer.provider-fixture.v1"
CHANNEL_ID = "volcengine"
MODEL_ID = "ark-code-latest"
BASE_URL = "https://ark.cn-beijing.volces.com/api/coding/v3"
_WORKSPACE_ROOT = Path(__file__).resolve().parents[2]
_PACKAGED_SEARCH = _WORKSPACE_ROOT / "core/yichen_llm_workbench/config/search.json"
_PERSON_ID = re.compile(r"[0-9a-f]{64}")
_RUN_DIRECTORY = re.compile(r"component-task-fixture-[A-Za-z0-9_-]{1,96}")
_SECRET_TEMP = re.compile(r"\.secrets\.json\.[A-Za-z0-9_-]+\.tmp")
_REPARSE_POINT = 0x400
_FAILURE_CODES = frozenset({
    "provider_fixture.arguments_invalid", "provider_fixture.path_invalid",
    "provider_fixture.root_in_use", "provider_fixture.source_invalid",
    "provider_fixture.initialization_failed", "provider_fixture.cleanup_failed",
    "provider_fixture.runtime_not_stopped",
    "provider_fixture.runtime_status_unavailable",
})
_INITIALIZATION_STAGES = frozenset({
    "source_read", "runtime_setup", "credential_resolve", "channel_draft",
    "web_bootstrap", "catalog_initialize", "catalog_apply", "settings_initialize",
    "credential_verify", "adapter_close",
})


class ProviderFixtureFailure(RuntimeError):
    def __init__(
        self, code: str, *, cleanup_complete: bool | None = None,
        stage: str | None = None,
    ):
        self.code = code if code in _FAILURE_CODES else "provider_fixture.initialization_failed"
        self.cleanup_complete = cleanup_complete
        self.stage = stage if stage in _INITIALIZATION_STAGES else None
        super().__init__(self.code)


class _FixedArgumentParser(argparse.ArgumentParser):
    def error(self, message):
        raise ProviderFixtureFailure("provider_fixture.arguments_invalid")


@dataclass(frozen=True)
class ProviderFixtureLocation:
    source_config: Path
    fixture_data_root: Path
    fixture_person_id: str

    @property
    def control_root(self) -> Path:
        return (self.fixture_data_root / "sidecars/llm-workbench"
                / self.fixture_person_id / "v2_control")


@dataclass(frozen=True)
class PreparedProviderFixture:
    location: ProviderFixtureLocation
    credential_ref: str
    credential_generation: int
    catalog_revision: int
    model_option_ref: str

    def feedback(self) -> dict[str, object]:
        return {
            "schema": SCHEMA, "operation": "prepare", "ok": True,
            "status": "configured", "channel_id": CHANNEL_ID, "model_id": MODEL_ID,
            "credential_ref": self.credential_ref,
            "credential_generation": self.credential_generation,
            "catalog_revision": self.catalog_revision,
            "model_option_ref": self.model_option_ref,
        }


def _check_existing_path(path: Path, *, regular_file: bool = False) -> None:
    try:
        metadata = path.lstat()
        if (stat.S_ISLNK(metadata.st_mode)
                or getattr(metadata, "st_file_attributes", 0) & _REPARSE_POINT):
            raise ProviderFixtureFailure("provider_fixture.path_invalid")
        if regular_file and not stat.S_ISREG(metadata.st_mode):
            raise ProviderFixtureFailure("provider_fixture.path_invalid")
        if not regular_file and not stat.S_ISDIR(metadata.st_mode):
            raise ProviderFixtureFailure("provider_fixture.path_invalid")
    except OSError:
        raise ProviderFixtureFailure("provider_fixture.path_invalid") from None


def _check_ancestors(path: Path) -> None:
    for current in reversed((path, *path.parents)):
        if current.exists() or current.is_symlink():
            _check_existing_path(current)


def capture_provider_fixture(
    source_config: str | Path, fixture_data_root: str | Path, fixture_person_id: str,
) -> ProviderFixtureLocation:
    """Capture only an owned runtime_state Task root, not an arbitrary data owner."""
    if (not isinstance(fixture_person_id, str)
            or _PERSON_ID.fullmatch(fixture_person_id) is None
            or set(fixture_person_id) == {"0"}):
        raise ProviderFixtureFailure("provider_fixture.path_invalid")
    source, target = Path(source_config), Path(fixture_data_root)
    if (not source.is_absolute() or not target.is_absolute()
            or ".." in source.parts or ".." in target.parts):
        raise ProviderFixtureFailure("provider_fixture.path_invalid")
    _check_ancestors(source)
    _check_ancestors(target)
    try:
        source = source.resolve()
        target = target.resolve()
        expected_parent = (_WORKSPACE_ROOT / "runtime_state").resolve()
        if (target.name != "host-data" or target.parent.parent != expected_parent
                or _RUN_DIRECTORY.fullmatch(target.parent.name) is None
                or target == source or target.is_relative_to(source)
                or source.is_relative_to(target)):
            raise ProviderFixtureFailure("provider_fixture.path_invalid")
        location = ProviderFixtureLocation(source, target, fixture_person_id)
        _check_ancestors(location.control_root)
        return location
    except OSError:
        raise ProviderFixtureFailure("provider_fixture.path_invalid") from None


def _selected_source_channel(location: ProviderFixtureLocation):
    try:
        _check_existing_path(location.source_config / "channels.json", regular_file=True)
        channels = ReadOnlySourceStore(location.source_config).load_channels()
        selected = [item for item in channels.channels if item.channel_id == CHANNEL_ID]
        if len(selected) != 1:
            raise ValueError
        channel = selected[0]
        models = [model for model in channel.models if model.model_id == MODEL_ID]
        if (len(models) != 1 or channel.provider_id != CHANNEL_ID
                or channel.adapter != CHANNEL_ID or not channel.enabled
                or channel.channel_role != "chat" or channel.auth_kind != "bearer"
                or channel.base_url.rstrip("/") != BASE_URL
                or Operation.CHAT not in models[0].operations
                or models[0].provider_model != MODEL_ID):
            raise ValueError
        return channel
    except Exception:
        raise ProviderFixtureFailure("provider_fixture.source_invalid") from None


def _configure(location: ProviderFixtureLocation) -> PreparedProviderFixture:
    adapter = None
    stage = "source_read"
    try:
        channel = _selected_source_channel(location)
        stage = "runtime_setup"
        runtime = RuntimeConfig.model_validate({
            "media": {"artifact_dir": str(location.fixture_data_root / "provider-fixture-artifacts"),
                      "allowed_local_roots": [str(location.fixture_data_root)]},
        })
        adapter = VolcengineAdapter(
            channel, runtime, ArtifactManager(runtime.media, base_dir=location.fixture_data_root),
        )
        stage = "credential_resolve"
        # Resolve exactly the selected original channel without dispatching a request.
        secret = SecretStr(adapter._credential_value(required=True, repeated_prefixes=("sk-",)))
        stage = "channel_draft"
        channel_payload = channel.model_dump(
            mode="json", exclude={"api_key", "credential_ref", "activation_explicit"},
        )
        channel_payload["models"] = [model.model_dump(mode="json") for model in channel.models
                                     if model.model_id == MODEL_ID]
        draft = validate_json_value(ProviderChannelDraft, channel_payload)
        stage = "web_bootstrap"
        WebManagementAuthority(location.control_root).bootstrap_from_legacy(
            channels_payload=ChannelsConfig(channels=[]).model_dump(mode="json"),
            search_payload=read_json_object(_PACKAGED_SEARCH),
        )
        stage = "catalog_initialize"
        authority = ProviderCatalogAuthority(location.control_root)
        initial = authority.initialize()
        stage = "catalog_apply"
        request = ProviderCatalogApplyRequest(
            operation="llm.management.providers.apply",
            caller_idempotency_key="component-consumer-provider-bootstrap",
            expected_revision=initial.catalog_revision,
            mutation=ProviderCatalogPutChannelMutation(
                channel=draft, credential_action="set",
                expected_credential_generation=0, credential_value=secret,
            ),
        )
        command_ref = "provider-command:" + canonical_sha256({
            "purpose": SCHEMA, "fixture_data_root": str(location.fixture_data_root),
            "fixture_person_id": location.fixture_person_id,
            "channel_id": CHANNEL_ID, "model_id": MODEL_ID,
        })
        result = authority.apply_mutation(
            request, command_ref=command_ref,
            request_sha256=provider_catalog_request_sha256(request),
        )
        stage = "settings_initialize"
        model_ref = provider_model_option_ref(CHANNEL_ID, MODEL_ID)
        WorkbenchV2SettingsStore(location.control_root).initialize(WorkbenchV2Settings(
            default_main_model_ref=model_ref,
            role_default_model_refs=RoleModelDefaults(chat=model_ref),
            allowed_child_model_refs=(model_ref,),
        ))
        stage = "credential_verify"
        projection = next(item for item in result.snapshot.channels
                          if item.channel.channel_id == CHANNEL_ID).credential
        if projection is None or not projection.credential_present:
            raise ProviderFixtureFailure("provider_fixture.initialization_failed")
        return PreparedProviderFixture(
            location, projection.credential_ref, projection.generation,
            result.snapshot.catalog_revision, model_ref,
        )
    except BaseException:
        raise ProviderFixtureFailure(
            "provider_fixture.initialization_failed", stage=stage,
        ) from None
    finally:
        if adapter is not None:
            try:
                adapter.close()
            except BaseException:
                raise ProviderFixtureFailure(
                    "provider_fixture.initialization_failed", stage="adapter_close",
                ) from None


def _require_runtime_exit(runtime_never_started: bool, exited_pids: Sequence[int]) -> None:
    if (type(runtime_never_started) is not bool or len(exited_pids) > 16
            or runtime_never_started == bool(exited_pids)
            or any(type(pid) is not int or pid <= 0 or pid > 0xffffffff for pid in exited_pids)):
        raise ProviderFixtureFailure("provider_fixture.runtime_not_stopped")
    if runtime_never_started:
        return
    try:
        import psutil
        for pid in exited_pids:
            try:
                if psutil.Process(pid).is_running():
                    raise ProviderFixtureFailure("provider_fixture.runtime_not_stopped")
            except psutil.NoSuchProcess:
                continue
    except ProviderFixtureFailure:
        raise
    except Exception:
        raise ProviderFixtureFailure("provider_fixture.runtime_status_unavailable") from None


def cleanup_provider_fixture(
    location: ProviderFixtureLocation, *, runtime_never_started: bool = False,
    exited_pids: Sequence[int] = (),
) -> dict[str, object]:
    """Caller must join its original owned runtime; this helper never stops a process."""
    _require_runtime_exit(runtime_never_started, exited_pids)
    captured = capture_provider_fixture(
        location.source_config, location.fixture_data_root, location.fixture_person_id,
    )
    if captured != location:
        raise ProviderFixtureFailure("provider_fixture.path_invalid")
    control = captured.control_root
    if not control.exists():
        return {"schema": SCHEMA, "operation": "cleanup", "ok": True,
                "status": "cleaned", "method": "absent", "secret_temps_removed": 0}
    try:
        # Inspect only this captured directory; validate every candidate before changing any file.
        candidates = [item for item in control.iterdir()
                      if item.name == "secrets.json" or _SECRET_TEMP.fullmatch(item.name)]
        for item in candidates:
            _check_existing_path(item, regular_file=True)
        secrets_path = control / "secrets.json"
        method = "absent"
        clear_failed = False
        if secrets_path.exists():
            try:
                projection = CredentialStore(control).clear_channel_secret(CHANNEL_ID)
                if projection.credential_present:
                    raise ValueError
                method = "original_store_cleared"
            except Exception:
                clear_failed = True
                _check_ancestors(control)
                _check_existing_path(secrets_path, regular_file=True)
                secrets_path.unlink()
                method = "damaged_secret_file_removed"
        removed = 0
        for item in candidates:
            if item.name != "secrets.json":
                _check_existing_path(item, regular_file=True)
                item.unlink()
                removed += 1
        if clear_failed:
            # A failed atomic clear can itself leave a secret temp in this captured directory.
            for item in control.iterdir():
                if _SECRET_TEMP.fullmatch(item.name):
                    _check_existing_path(item, regular_file=True)
                    item.unlink()
                    removed += 1
        return {"schema": SCHEMA, "operation": "cleanup", "ok": True,
                "status": "cleaned", "method": method, "secret_temps_removed": removed}
    except ProviderFixtureFailure:
        raise
    except Exception:
        raise ProviderFixtureFailure("provider_fixture.cleanup_failed") from None


def prepare_provider_fixture(
    source_config: str | Path, fixture_data_root: str | Path, fixture_person_id: str,
) -> PreparedProviderFixture:
    location = capture_provider_fixture(source_config, fixture_data_root, fixture_person_id)
    try:
        location.control_root.mkdir(parents=True, exist_ok=False)
    except FileExistsError:
        raise ProviderFixtureFailure("provider_fixture.root_in_use") from None
    except OSError:
        raise ProviderFixtureFailure("provider_fixture.path_invalid") from None
    try:
        return _configure(location)
    except BaseException as error:
        # Activation happens only after success; this newly created control root has no worker.
        try:
            cleanup_provider_fixture(location, runtime_never_started=True)
        except Exception:
            raise ProviderFixtureFailure(
                "provider_fixture.cleanup_failed", cleanup_complete=False,
            ) from None
        raise ProviderFixtureFailure(
            "provider_fixture.initialization_failed", cleanup_complete=True,
            stage=error.stage if isinstance(error, ProviderFixtureFailure) else None,
        ) from None


def main(argv: Sequence[str] | None = None) -> int:
    parser = _FixedArgumentParser(add_help=False)
    parser.add_argument("operation", choices=("prepare", "cleanup"))
    parser.add_argument("--source-config", required=True)
    parser.add_argument("--fixture-data-root", required=True)
    parser.add_argument("--fixture-person-id", required=True)
    exit_proof = parser.add_mutually_exclusive_group()
    exit_proof.add_argument("--runtime-never-started", action="store_true")
    exit_proof.add_argument("--exited-pid", action="append", type=int, default=[])
    operation = "unknown"
    try:
        args = parser.parse_args(argv)
        operation = args.operation
        if operation == "prepare":
            if args.runtime_never_started or args.exited_pid:
                raise ProviderFixtureFailure("provider_fixture.arguments_invalid")
            result = prepare_provider_fixture(
                args.source_config, args.fixture_data_root, args.fixture_person_id,
            ).feedback()
        else:
            result = cleanup_provider_fixture(capture_provider_fixture(
                args.source_config, args.fixture_data_root, args.fixture_person_id,
            ), runtime_never_started=args.runtime_never_started, exited_pids=args.exited_pid)
        print(json.dumps(result, sort_keys=True))
        return 0
    except ProviderFixtureFailure as error:
        result = {"schema": SCHEMA, "operation": operation, "ok": False, "code": error.code}
        if error.cleanup_complete is not None:
            result["cleanup_complete"] = error.cleanup_complete
        if error.stage is not None:
            result["stage"] = error.stage
    except BaseException:
        result = {"schema": SCHEMA, "operation": operation, "ok": False,
                  "code": "provider_fixture.arguments_invalid"}
    print(json.dumps(result, sort_keys=True))
    return 1


if __name__ == "__main__":
    sys.exit(main())
