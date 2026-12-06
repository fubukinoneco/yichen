from __future__ import annotations

import re
import warnings
from collections.abc import Mapping
from enum import StrEnum
from pathlib import Path
from typing import Any, Literal, Self

from pydantic import Field, field_validator, model_validator

from ..contracts import (
    RETIRED_WEB_SEARCH_BACKENDS,
    WEB_SEARCH_RETIREMENT_NOTICE,
    WebSearchBackend,
    WebSearchSafeSearch,
    WebSearchTimeRange,
)
from .config import (
    ConfigError,
    StrictConfigModel,
    atomic_write_json,
    path_lock,
    read_json_object,
    validate_json_value,
)
from .contracts import canonical_sha256
from .credential_store import (
    BootstrapPhaseHook,
    CREDENTIAL_REF_PATTERN,
    CredentialBootstrapResult,
    CredentialProjection,
    CredentialStore,
    CredentialStoreError,
    native_search_credential_ref,
)


WEB_MANAGEMENT_SCHEMA_VERSION: Literal["1.0"] = "1.0"
WEB_MANAGEMENT_FILENAME = "web_management.json"
WEB_CREDENTIAL_MISSING_REASON = "required-credential-missing"


class WebManagementError(RuntimeError):
    pass


class WebManagementRevisionConflict(WebManagementError):
    def __init__(self, *, expected_revision: int, current_revision: int) -> None:
        self.expected_revision = expected_revision
        self.current_revision = current_revision
        super().__init__("web management expected revision does not match")


class WebCredentialGenerationConflict(WebManagementError):
    def __init__(self, *, expected_generation: int, current_generation: int) -> None:
        self.expected_generation = expected_generation
        self.current_generation = current_generation
        super().__init__("web credential expected generation does not match")


class WebCredentialState(StrEnum):
    NO_CREDENTIAL = "no-credential"
    PRESENT = "present"
    MISSING = "missing"


class WebManagementAvailability(StrEnum):
    AVAILABLE = "available"
    DORMANT = "dormant"


class WebPolicySettings(StrictConfigModel):
    backend: WebSearchBackend = WebSearchBackend.LOCAL_NO_API
    default_limit: int = Field(default=8, ge=1, le=20, strict=True)
    default_region: str = Field(default="cn-zh", min_length=2, max_length=17)
    default_safesearch: WebSearchSafeSearch = WebSearchSafeSearch.MODERATE
    default_time_range: WebSearchTimeRange | None = None
    request_timeout_seconds: float = Field(default=15.0, ge=2.0, le=60.0)

    @field_validator("default_region")
    @classmethod
    def normalize_region(cls, value: str) -> str:
        normalized = value.strip().lower()
        if re.fullmatch(
            r"[a-z0-9]{2,8}(?:-[a-z0-9]{2,8})?",
            normalized,
        ) is None:
            raise ValueError("web search region is invalid")
        return normalized


class FrozenWebManagementSnapshot(StrictConfigModel):
    """Immutable, non-secret input for one future kernel construction."""

    schema_version: Literal["1.0"] = WEB_MANAGEMENT_SCHEMA_VERSION
    revision: int = Field(ge=1, strict=True)
    backend: WebSearchBackend
    default_limit: int = Field(ge=1, le=20, strict=True)
    default_region: str = Field(min_length=2, max_length=17)
    default_safesearch: WebSearchSafeSearch
    default_time_range: WebSearchTimeRange | None = None
    request_timeout_seconds: float = Field(ge=2.0, le=60.0)
    credential_ref: str | None = Field(
        default=None,
        pattern=CREDENTIAL_REF_PATTERN,
    )
    credential_present: bool = False
    credential_generation: int = Field(default=0, ge=0, strict=True)
    credential_state: WebCredentialState
    availability: WebManagementAvailability
    unavailable_reason: Literal["required-credential-missing"] | None = None
    snapshot_sha256: str = Field(pattern=r"^[0-9a-f]{64}$")

    @model_validator(mode="after")
    def validate_snapshot(self) -> Self:
        WebPolicySettings(
            backend=self.backend,
            default_limit=self.default_limit,
            default_region=self.default_region,
            default_safesearch=self.default_safesearch,
            default_time_range=self.default_time_range,
            request_timeout_seconds=self.request_timeout_seconds,
        )
        if self.backend is WebSearchBackend.LOCAL_NO_API:
            if (
                self.credential_ref is not None
                or self.credential_present
                or self.credential_generation != 0
                or self.credential_state is not WebCredentialState.NO_CREDENTIAL
                or self.availability is not WebManagementAvailability.AVAILABLE
                or self.unavailable_reason is not None
            ):
                raise ValueError("no-credential web management state is invalid")
        else:
            expected_ref = native_search_credential_ref(self.backend.value)
            if self.credential_ref != expected_ref:
                raise ValueError("web management credential_ref is not canonical")
            if self.credential_present:
                if (
                    self.credential_generation < 1
                    or self.credential_state is not WebCredentialState.PRESENT
                    or self.availability is not WebManagementAvailability.AVAILABLE
                    or self.unavailable_reason is not None
                ):
                    raise ValueError("configured web credential state is invalid")
            elif (
                self.credential_state is not WebCredentialState.MISSING
                or self.availability is not WebManagementAvailability.DORMANT
                or self.unavailable_reason != WEB_CREDENTIAL_MISSING_REASON
            ):
                raise ValueError("missing web credential state is invalid")

        unsigned = self.model_dump(mode="json", exclude={"snapshot_sha256"})
        if self.snapshot_sha256 != canonical_sha256(unsigned):
            raise ValueError("web management snapshot digest does not match")
        return self

    @property
    def policy(self) -> WebPolicySettings:
        return WebPolicySettings(
            backend=self.backend,
            default_limit=self.default_limit,
            default_region=self.default_region,
            default_safesearch=self.default_safesearch,
            default_time_range=self.default_time_range,
            request_timeout_seconds=self.request_timeout_seconds,
        )


class SharedWorkbenchWebConfiguration:
    """Old Control shape, projected from the current Beichen search registration."""

    def __init__(self, path: Path, *, fence=None, channel_permit_root=None) -> None:
        from core.llm_core.search_channels import BeichenSearchChannels

        self._owner = BeichenSearchChannels(path)
        self._fence = fence
        self._root = path.parent if channel_permit_root is None else channel_permit_root
        self._published = None

    def capture(self):
        try:
            return self._owner.read_configuration().primary_channel("workbench")
        except Exception:
            raise WebManagementError("Beichen search registration is unavailable") from None

    def publish(self, value) -> None:
        self._published = value

    def safety_grant(self, value):
        return value.safety_grant

    def freeze_snapshot(self) -> FrozenWebManagementSnapshot:
        value = self._published
        if value is None:
            payload = _snapshot_payload(policy=WebPolicySettings(default_limit=5), revision=1, projection=None)
            payload["snapshot_sha256"] = canonical_sha256(payload)
            return validate_json_value(FrozenWebManagementSnapshot, payload)
        policy = WebPolicySettings(
            backend=WebSearchBackend(value.backend), default_limit=value.default_limit,
            request_timeout_seconds=value.request_timeout_seconds,
        )
        projection = None
        if policy.backend is WebSearchBackend.DEEPSEEK_API:
            projection = CredentialProjection(
                credential_ref=native_search_credential_ref(value.backend),
                credential_present=bool(value.api_key.get_secret_value()),
                generation=value.policy_revision + 1,
            )
        payload = _snapshot_payload(policy=policy, revision=value.policy_revision + 1, projection=projection)
        payload["snapshot_sha256"] = canonical_sha256(payload)
        return validate_json_value(FrozenWebManagementSnapshot, payload)

    def service_settings(self, value=None):
        from ..contracts import WebSearchSettingsConfig

        if value is None:
            value = self._published
        if value is None:
            raise WebManagementError("Beichen search channel has not been refreshed")
        return WebSearchSettingsConfig(
            backend=WebSearchBackend(value.backend),
            api_key=value.api_key.get_secret_value() if value.backend == "deepseek_api" else "",
            default_limit=value.default_limit,
            request_timeout_seconds=value.request_timeout_seconds,
        )

    def request_timeout_seconds(self) -> float:
        value = self._published
        if value is None:
            raise WebManagementError("Beichen search channel has not been refreshed")
        return value.request_timeout_seconds

    def execution_permit(self, *, cancelled, timeout_seconds):
        from contextlib import contextmanager
        from core.llm_core.channel_permit import physical_channel_permit

        @contextmanager
        def lease():
            value = self._published
            if value is None:
                raise WebManagementError("Beichen search channel has not been refreshed")
            if self._fence is None:
                hold = physical_channel_permit(self._root, value.permit_id, 1,
                    timeout_seconds=timeout_seconds, cancelled=cancelled)
            else:
                hold = self._fence.effect_permit(self._root, value.permit_id, 1, self.safety_grant(value),
                    timeout_seconds=timeout_seconds, cancelled=cancelled, search=True)
            with hold:
                yield value

        return lease()


class WebManagementAuthority:
    """Sole v2-control writer for the non-secret web management snapshot."""

    def __init__(
        self,
        config_dir: str | Path,
        *,
        credential_store: CredentialStore | None = None,
    ) -> None:
        self.config_dir = Path(config_dir).resolve()
        self.snapshot_path = self.config_dir / WEB_MANAGEMENT_FILENAME
        store = credential_store or CredentialStore(self.config_dir)
        if type(store) is not CredentialStore or store.config_dir != self.config_dir:
            raise WebManagementError(
                "web management credential authority has a foreign control root"
            )
        self.credential_store = store
        self._lock = path_lock(self.snapshot_path)

    def bootstrap_from_legacy(
        self,
        *,
        channels_payload: Mapping[str, Any],
        search_payload: Mapping[str, Any],
        phase_hook: BootstrapPhaseHook | None = None,
    ) -> tuple[CredentialBootstrapResult, FrozenWebManagementSnapshot]:
        """Install the one-time copied seed and freeze its first web snapshot."""

        with self._lock:
            try:
                bootstrap = self.credential_store.bootstrap_legacy_catalogs(
                    channels_payload=channels_payload,
                    search_payload=search_payload,
                    phase_hook=phase_hook,
                )
                self.credential_store.initialize()
            except CredentialStoreError:
                raise WebManagementError(
                    "Workbench web management legacy bootstrap failed"
                ) from None

            if not self.snapshot_path.exists():
                # The scrubbed search catalog is a one-time migration seed.  Once
                # this snapshot is durable, policy reads never consult it again.
                policy = _policy_from_sanitized_search(
                    read_json_object(self.credential_store.search_path)
                )
                snapshot = self._snapshot_for_policy(policy, revision=1)
                self._write(snapshot)
                return bootstrap, snapshot
            return bootstrap, self._load_and_synchronize()

    def freeze_snapshot(self) -> FrozenWebManagementSnapshot:
        with self._lock:
            try:
                self.credential_store.initialize()
            except CredentialStoreError:
                raise WebManagementError(
                    "Workbench web management credential state is unavailable"
                ) from None
            if not self.snapshot_path.exists():
                raise WebManagementError(
                    "Workbench web management has not been bootstrapped"
                )
            return self._load_and_synchronize()

    def replace_policy(
        self,
        policy: WebPolicySettings,
        *,
        expected_revision: int | None = None,
    ) -> FrozenWebManagementSnapshot:
        if type(policy) is not WebPolicySettings:
            raise WebManagementError("Workbench web policy replacement is invalid")
        with self._lock:
            current = self.freeze_snapshot()
            self._require_revision(current, expected_revision)
            if current.policy == policy:
                return current
            replacement = self._snapshot_for_policy(
                policy,
                revision=current.revision + 1,
            )
            self._write(replacement)
            return replacement

    def rotate_credential(
        self,
        value: str,
        *,
        expected_revision: int | None = None,
        expected_generation: int | None = None,
    ) -> FrozenWebManagementSnapshot:
        with self._lock:
            current = self.freeze_snapshot()
            self._require_revision(current, expected_revision)
            self._require_credential_generation(current, expected_generation)
            if current.backend is WebSearchBackend.LOCAL_NO_API:
                raise WebManagementError(
                    "the selected web backend has no credential binding"
                )
            try:
                self.credential_store.set_native_search_secret(
                    current.backend.value,
                    value,
                )
            except CredentialStoreError:
                raise WebManagementError(
                    "Workbench web credential rotation failed"
                ) from None
            return self._load_and_synchronize()

    def clear_credential(
        self,
        *,
        expected_revision: int | None = None,
        expected_generation: int | None = None,
    ) -> FrozenWebManagementSnapshot:
        with self._lock:
            current = self.freeze_snapshot()
            self._require_revision(current, expected_revision)
            self._require_credential_generation(current, expected_generation)
            if current.backend is WebSearchBackend.LOCAL_NO_API:
                raise WebManagementError(
                    "the selected web backend has no credential binding"
                )
            try:
                self.credential_store.clear_native_search_secret(
                    current.backend.value
                )
            except CredentialStoreError:
                raise WebManagementError(
                    "Workbench web credential clear failed"
                ) from None
            return self._load_and_synchronize()

    @staticmethod
    def _require_revision(
        current: FrozenWebManagementSnapshot,
        expected_revision: int | None,
    ) -> None:
        if expected_revision is None:
            return
        if type(expected_revision) is not int or expected_revision < 1:
            raise WebManagementError("web management expected revision is invalid")
        if expected_revision != current.revision:
            raise WebManagementRevisionConflict(
                expected_revision=expected_revision,
                current_revision=current.revision,
            )

    @staticmethod
    def _require_credential_generation(
        current: FrozenWebManagementSnapshot,
        expected_generation: int | None,
    ) -> None:
        if expected_generation is None:
            return
        if type(expected_generation) is not int or expected_generation < 0:
            raise WebManagementError("web credential expected generation is invalid")
        if expected_generation != current.credential_generation:
            raise WebCredentialGenerationConflict(
                expected_generation=expected_generation,
                current_generation=current.credential_generation,
            )

    def _load_and_synchronize(self) -> FrozenWebManagementSnapshot:
        current = self._load()
        synchronized = self._snapshot_for_policy(
            current.policy,
            revision=current.revision,
        )
        if _credential_facts(synchronized) == _credential_facts(current):
            return current
        synchronized = self._snapshot_for_policy(
            current.policy,
            revision=current.revision + 1,
        )
        self._write(synchronized)
        return synchronized

    def _snapshot_for_policy(
        self,
        policy: WebPolicySettings,
        *,
        revision: int,
    ) -> FrozenWebManagementSnapshot:
        projection = (
            None
            if policy.backend is WebSearchBackend.LOCAL_NO_API
            else self.credential_store.describe_native_search(policy.backend.value)
        )
        payload = _snapshot_payload(
            policy=policy,
            revision=revision,
            projection=projection,
        )
        payload["snapshot_sha256"] = canonical_sha256(payload)
        try:
            return validate_json_value(FrozenWebManagementSnapshot, payload)
        except ValueError:
            raise WebManagementError(
                "Workbench web management snapshot could not be frozen"
            ) from None

    def _load(self) -> FrozenWebManagementSnapshot:
        try:
            payload = read_json_object(self.snapshot_path)
            if isinstance(payload.get("backend"), str) and payload["backend"] in RETIRED_WEB_SEARCH_BACKENDS:
                return self._retire_snapshot(payload)
            return FrozenWebManagementSnapshot.model_validate_json(
                self.snapshot_path.read_text(encoding="utf-8")
            )
        except (OSError, ValueError, ConfigError):
            raise WebManagementError(
                "Workbench web management snapshot is invalid"
            ) from None

    def _retire_snapshot(self, payload: Mapping[str, Any]) -> FrozenWebManagementSnapshot:
        unsigned = dict(payload)
        digest = unsigned.pop("snapshot_sha256", None)
        if digest != canonical_sha256(unsigned):
            raise ValueError("retired web management snapshot digest does not match")
        old_backend = payload["backend"]
        old_ref = payload.get("credential_ref")
        expected_ref = (
            native_search_credential_ref(old_backend)
            if old_backend == "brave_api" else None
        )
        if old_ref != expected_ref:
            raise ValueError("retired web management credential_ref is not canonical")
        # Validate every original field and credential-state invariant before
        # retiring its binding; only the closed backend enum has changed.
        validation = dict(payload)
        validation["backend"] = (
            WebSearchBackend.DEEPSEEK_API.value
            if old_backend == "brave_api" else WebSearchBackend.LOCAL_NO_API.value
        )
        if old_ref is not None:
            validation["credential_ref"] = native_search_credential_ref(
                WebSearchBackend.DEEPSEEK_API.value
            )
        validation["snapshot_sha256"] = canonical_sha256(
            {key: value for key, value in validation.items() if key != "snapshot_sha256"}
        )
        validated = validate_json_value(FrozenWebManagementSnapshot, validation)
        policy = validated.policy.model_copy(
            update={"backend": WebSearchBackend.LOCAL_NO_API}
        )
        replacement = self._snapshot_for_policy(policy, revision=validated.revision + 1)
        self._write(replacement)
        warnings.warn(WEB_SEARCH_RETIREMENT_NOTICE, RuntimeWarning, stacklevel=2)
        return replacement

    def _write(self, snapshot: FrozenWebManagementSnapshot) -> None:
        atomic_write_json(
            self.snapshot_path,
            snapshot.model_dump(mode="json"),
        )


def _policy_from_sanitized_search(
    payload: Mapping[str, Any],
) -> WebPolicySettings:
    allowed = {
        "schema_version",
        "backend",
        "default_limit",
        "default_region",
        "default_safesearch",
        "default_time_range",
        "request_timeout_seconds",
        "credential_ref",
        "credential_present",
        "credential_generation",
    }
    if (
        not isinstance(payload, Mapping)
        or payload.get("schema_version") != "2.0"
        or set(payload) - allowed
        or "api_key" in payload
    ):
        raise WebManagementError(
            "Workbench v2 search policy seed is invalid"
        )
    backend = payload.get("backend")
    if isinstance(backend, str) and backend in RETIRED_WEB_SEARCH_BACKENDS:
        backend = WebSearchBackend.LOCAL_NO_API.value
        warnings.warn(WEB_SEARCH_RETIREMENT_NOTICE, RuntimeWarning, stacklevel=2)
    try:
        return WebPolicySettings(
            backend=WebSearchBackend(backend),
            default_limit=payload.get("default_limit", 8),
            default_region=payload.get("default_region", "cn-zh"),
            default_safesearch=WebSearchSafeSearch(
                payload.get("default_safesearch", "moderate")
            ),
            default_time_range=(
                None
                if payload.get("default_time_range") is None
                else WebSearchTimeRange(payload["default_time_range"])
            ),
            request_timeout_seconds=float(
                payload.get("request_timeout_seconds", 15.0)
            ),
        )
    except (TypeError, ValueError):
        raise WebManagementError(
            "Workbench v2 search policy seed is invalid"
        ) from None


def _snapshot_payload(
    *,
    policy: WebPolicySettings,
    revision: int,
    projection: CredentialProjection | None,
) -> dict[str, Any]:
    payload: dict[str, Any] = {
        "schema_version": WEB_MANAGEMENT_SCHEMA_VERSION,
        "revision": revision,
        **policy.model_dump(mode="json"),
    }
    if projection is None:
        payload.update(
            {
                "credential_ref": None,
                "credential_present": False,
                "credential_generation": 0,
                "credential_state": WebCredentialState.NO_CREDENTIAL.value,
                "availability": WebManagementAvailability.AVAILABLE.value,
                "unavailable_reason": None,
            }
        )
    elif projection.credential_present:
        payload.update(
            {
                "credential_ref": projection.credential_ref,
                "credential_present": True,
                "credential_generation": projection.generation,
                "credential_state": WebCredentialState.PRESENT.value,
                "availability": WebManagementAvailability.AVAILABLE.value,
                "unavailable_reason": None,
            }
        )
    else:
        payload.update(
            {
                "credential_ref": projection.credential_ref,
                "credential_present": False,
                "credential_generation": projection.generation,
                "credential_state": WebCredentialState.MISSING.value,
                "availability": WebManagementAvailability.DORMANT.value,
                "unavailable_reason": WEB_CREDENTIAL_MISSING_REASON,
            }
        )
    return payload


def _credential_facts(
    snapshot: FrozenWebManagementSnapshot,
) -> tuple[object, ...]:
    return (
        snapshot.credential_ref,
        snapshot.credential_present,
        snapshot.credential_generation,
        snapshot.credential_state,
        snapshot.availability,
        snapshot.unavailable_reason,
    )


__all__ = [
    "WEB_CREDENTIAL_MISSING_REASON",
    "WEB_MANAGEMENT_FILENAME",
    "WEB_MANAGEMENT_SCHEMA_VERSION",
    "FrozenWebManagementSnapshot",
    "WebCredentialState",
    "WebCredentialGenerationConflict",
    "WebManagementAuthority",
    "WebManagementAvailability",
    "WebManagementError",
    "WebManagementRevisionConflict",
    "WebPolicySettings",
]
