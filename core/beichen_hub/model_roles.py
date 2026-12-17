from __future__ import annotations

import json
import os
import threading
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Callable
from uuid import uuid4

from .personality_model import (
    ConcurrencyOutcomeKind,
    PersonalityModelBinding,
    PersonalityModelControlService,
    PersonalityModelReadStatus,
    SwitchOutcomeKind,
)


MODEL_ROLE_OPERATIONS = {
    "primary_chat": "chat",
    "vision": "image_understanding",
    "tts": "text_to_speech",
    "stt": "speech_to_text",
    "embedding": "embedding",
    "rerank": "rerank",
}
OPTIONAL_MODEL_ROLES = {"vision", "embedding", "rerank"}
SWITCHABLE_MODEL_ROLES = {"tts", "stt", "vision"}


def _utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


class _UnreadableRoleSettings(ValueError):
    pass


def _unique_role_object(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate model role field")
    return result


def _saved_vision_requested(saved: dict[str, Any] | None) -> bool:
    raw = (saved or {}).get("roles", {}).get("vision")
    return raw is not None and (not isinstance(raw, dict) or raw.get("enabled") is not False)


class ModelRoleSettings:
    """Persistent specialist bindings plus the unique personality-model binding."""

    def __init__(
        self,
        path: str | Path,
        route_provider: Callable[[], list[dict[str, Any]]],
    ) -> None:
        self._path = Path(path)
        self._route_provider = route_provider
        self._lock = threading.RLock()
        self._personality_model: PersonalityModelControlService | None = None

    def bind_personality_model(
        self,
        service: PersonalityModelControlService,
    ) -> None:
        with self._lock:
            self._personality_model = service

    def get(self, *, for_chat_images: bool = False) -> dict[str, Any]:
        with self._lock:
            routes = self._route_provider()
            problem = None
            try:
                saved = self._read(strict=True)
            except _UnreadableRoleSettings:
                saved = None
                problem = "settings_unreadable"
            roles = self._normalize(saved, routes)
            roles = self._with_personality_binding(roles, routes)
            result = self._result(roles, routes)
            if roles["vision"] is None and _saved_vision_requested(saved):
                problem = "binding_unavailable"
            if problem:
                result["vision_binding_problem"] = problem
                if for_chat_images:
                    # A broken or unreadable selection is not permission to send originals elsewhere.
                    result["roles"] = {**roles, "vision": {"enabled": True}}
            return result

    def update(self, value: dict[str, Any]) -> dict[str, Any]:
        with self._lock:
            routes = self._route_provider()
            roles = self._prepare_update(value, routes, require_runnable=True)
            roles = self._validate_roles(roles, routes, require_runnable=True)
            return self._commit_update(value, roles, routes)

    def update_with_activation(
        self,
        value: dict[str, Any],
        activator: Callable[[list[dict[str, str]]], None],
    ) -> dict[str, Any]:
        """Validate, activate all required routes, then persist role bindings.

        The activator receives one batch only after every resulting role binding
        has passed structural and credential validation. It must make the routes
        selectable before returning; settings are not persisted otherwise.
        """

        with self._lock:
            routes = self._route_provider()
            roles = self._prepare_update(value, routes, require_runnable=False)
            roles = self._validate_roles(roles, routes, require_runnable=False)
            activations = self._activation_requests(roles, routes)
            self._check_save_boundary(value, roles, routes)
            if activations:
                activator(activations)
            refreshed_routes = self._route_provider()
            roles = self._validate_roles(
                roles,
                refreshed_routes,
                require_runnable=True,
            )
            return self._commit_update(value, roles, refreshed_routes)

    def binding(self, role: str) -> dict[str, Any] | None:
        """Return the configured reference, not permission to invoke it."""

        if role not in MODEL_ROLE_OPERATIONS:
            raise ValueError(f"Unknown model role: {role}")
        value = self.get()
        if role == "primary_chat" and self._personality_model is not None:
            configured = value["personality_model"]["binding"]
            return {"enabled": True, **configured} if configured is not None else None
        return value["roles"][role]

    def runnable_binding(self, role: str) -> dict[str, Any] | None:
        if role not in MODEL_ROLE_OPERATIONS:
            raise ValueError(f"Unknown model role: {role}")
        with self._lock:
            routes = self._route_provider()
            if role == "primary_chat" and self._personality_model is not None:
                snapshot = self._personality_model.read(routes=routes)
                if (
                    snapshot.status != PersonalityModelReadStatus.READY
                    or snapshot.binding is None
                    or snapshot.route_selectable is not True
                ):
                    return None
                binding = {
                    "enabled": True,
                    "channel_id": snapshot.binding.channel_id,
                    "model_id": snapshot.binding.model_id,
                    "personality_generation": snapshot.state.generation,
                    "configuration_revision": snapshot.state.revision,
                }
                return binding
            try:
                binding = self._normalize(self._read(strict=True), routes)[role]
            except _UnreadableRoleSettings:
                return None
            return binding if self._binding_runnable(role, binding, routes) else None

    def clear_routes(self, routes: set[tuple[str, str]]) -> bool:
        """Explicitly clear persisted bindings that reference deleted routes."""

        targets = {
            (str(channel_id), str(model_id))
            for channel_id, model_id in routes
            if str(channel_id) and str(model_id)
        }
        if not targets:
            return False
        with self._lock:
            value = self._read()
            if value is None:
                return False
            changed = False
            primary_cleared = False
            raw_roles = value.get("roles")
            roles = dict(raw_roles) if isinstance(raw_roles, dict) else {}
            if "fallback_chat" in roles:
                roles.pop("fallback_chat", None)
                changed = True
            for role, raw_binding in tuple(roles.items()):
                if self._binding_route(raw_binding) not in targets:
                    continue
                roles[role] = None
                changed = True
                primary_cleared = primary_cleared or role == "primary_chat"

            legacy_route = self._binding_route(value)
            if legacy_route in targets or primary_cleared:
                value["channel_id"] = None
                value["model_id"] = None
                changed = True
                if not isinstance(raw_roles, dict):
                    roles["primary_chat"] = None

            if self._binding_route(value.get("selected")) in targets:
                value["selected"] = None
                changed = True

            if not changed:
                return False
            if roles or isinstance(raw_roles, dict):
                value["roles"] = roles
            self._write(value)
            return True

    def _normalize(
        self,
        value: dict[str, Any] | None,
        routes: list[dict[str, Any]],
    ) -> dict[str, dict[str, Any] | None]:
        raw_roles = value.get("roles") if isinstance(value, dict) else None
        roles: dict[str, dict[str, Any] | None] = {}
        for role, operation in MODEL_ROLE_OPERATIONS.items():
            if role == "primary_chat" and self._personality_model is not None:
                roles[role] = None
                continue
            explicitly_configured = isinstance(raw_roles, dict) and role in raw_roles
            raw = raw_roles.get(role) if explicitly_configured else None
            try:
                roles[role] = self._validate_binding(
                    role,
                    raw,
                    routes,
                    require_runnable=False,
                )
            except ValueError:
                roles[role] = None

            if roles[role] is None:
                if explicitly_configured:
                    continue
                if role == "primary_chat":
                    legacy = self._legacy_primary(value)
                    roles[role] = self._matching_binding(
                        legacy,
                        routes,
                        operation,
                        enabled=True,
                        require_runnable=False,
                    ) or self._first_binding(routes, operation, enabled=True)
                elif role == "stt":
                    roles[role] = self._preferred_local_binding(
                        routes, operation, "sensevoice_zh_int8", enabled=False
                    )
                elif role == "tts":
                    roles[role] = self._preferred_local_binding(
                        routes, operation, "vits_aishell3_zh_int8", enabled=False
                    )
                elif role not in OPTIONAL_MODEL_ROLES:
                    roles[role] = self._first_binding(routes, operation, enabled=True)
        return roles

    def _validate_binding(
        self,
        role: str,
        value: Any,
        routes: list[dict[str, Any]],
        *,
        require_runnable: bool = True,
    ) -> dict[str, Any] | None:
        if value is None:
            if role in OPTIONAL_MODEL_ROLES:
                return None
            if role in SWITCHABLE_MODEL_ROLES:
                return None
            raise ValueError(f"Model role {role} cannot be empty.")
        if not isinstance(value, dict):
            raise ValueError(f"Model role {role} must be an object or null.")
        value = dict(value)
        if value.get("channel_id") == "local_placeholder":
            # Legacy local speech channel was split into local_stt/local_tts.
            model_id = value.get("model_id")
            if model_id == "sensevoice_zh_int8":
                value["channel_id"] = "local_stt"
            elif model_id == "vits_aishell3_zh_int8":
                value["channel_id"] = "local_tts"
        channel_id = value.get("channel_id")
        model_id = value.get("model_id")
        enabled = value.get("enabled", True)
        if not isinstance(enabled, bool):
            raise ValueError(f"Model role {role} enabled must be boolean.")
        if (channel_id is None or model_id is None) and role in SWITCHABLE_MODEL_ROLES:
            if enabled:
                raise ValueError(f"Enabled model role {role} requires a model.")
            return None
        if not isinstance(channel_id, str) or not channel_id.strip():
            raise ValueError(f"Model role {role} requires a channel.")
        if not isinstance(model_id, str) or not model_id.strip():
            raise ValueError(f"Model role {role} requires a model.")
        operation = MODEL_ROLE_OPERATIONS[role]
        route = next(
            (
                item
                for item in routes
                if item.get("channel_id") == channel_id
                and item.get("model_id") == model_id
                and operation in item.get("operations", [])
            ),
            None,
        )
        if route is None:
            raise ValueError(
                f"Model role {role} does not support operation {operation}."
            )
        if enabled and require_runnable and not self._route_selectable(route):
            raise ValueError(f"Model role {role} is not selectable.")
        binding = {
            "enabled": enabled,
            "channel_id": channel_id,
            "model_id": model_id,
        }
        if role == "vision":
            caption_prompt = value.get("caption_prompt")
            if caption_prompt is not None:
                if not isinstance(caption_prompt, str):
                    raise ValueError(
                        "Vision caption prompt must be a string."
                    )
                normalized = caption_prompt.strip()
                if (
                    not normalized
                    or len(normalized) > 2000
                    or any(
                        ord(character) < 32 or ord(character) == 127
                        for character in normalized
                    )
                ):
                    raise ValueError(
                        "Vision caption prompt must be 1 through 2000 printable characters."
                    )
                binding["caption_prompt"] = normalized
        return binding

    def _prepare_update(
        self,
        value: dict[str, Any],
        routes: list[dict[str, Any]],
        *,
        require_runnable: bool,
    ) -> dict[str, dict[str, Any] | None]:
        requested = value.get("roles")
        writes_specialists = isinstance(requested, dict) and bool(set(requested) - {"primary_chat"})
        saved = self._read(strict=self._personality_model is None or writes_specialists)
        current = self._normalize(saved, routes)
        current = self._with_personality_binding(current, routes)
        if not isinstance(requested, dict):
            requested = {
                "primary_chat": {
                    "channel_id": value.get("channel_id"),
                    "model_id": value.get("model_id"),
                    "enabled": True,
                }
            }
        unknown = set(requested) - set(MODEL_ROLE_OPERATIONS)
        if unknown:
            raise ValueError("Unknown model role: " + ", ".join(sorted(unknown)))
        roles = dict(current)
        for role, raw_binding in requested.items():
            roles[role] = self._validate_binding(
                role,
                raw_binding,
                routes,
                require_runnable=require_runnable,
            )
        if roles["primary_chat"] is None:
            raise ValueError("A primary chat model is required.")
        return roles

    def _validate_roles(
        self,
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
        *,
        require_runnable: bool,
    ) -> dict[str, dict[str, Any] | None]:
        validated = {
            role: self._validate_binding(
                role,
                roles.get(role),
                routes,
                require_runnable=require_runnable,
            )
            for role in MODEL_ROLE_OPERATIONS
        }
        if validated["primary_chat"] is None:
            raise ValueError("A primary chat model is required.")
        return validated

    def _activation_requests(
        self,
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
    ) -> list[dict[str, str]]:
        activations: list[dict[str, str]] = []
        seen: set[tuple[str, str, str]] = set()
        for role, operation in MODEL_ROLE_OPERATIONS.items():
            binding = roles[role]
            if binding is None or not binding.get("enabled", True):
                continue
            route = self._find_route(role, binding, routes)
            if route is None:
                raise ValueError(
                    f"Model role {role} does not support operation {operation}."
                )
            if route.get("credential_ready") is False:
                raise ValueError(f"Model role {role} credential is not available.")
            if self._route_selectable(route):
                continue
            if route.get("enabled", False):
                raise ValueError(f"Model role {role} is not selectable.")
            key = (str(binding["channel_id"]), str(binding["model_id"]), operation)
            if key in seen:
                continue
            seen.add(key)
            activations.append(
                {
                    "role": role,
                    "operation": operation,
                    "channel_id": key[0],
                    "model_id": key[1],
                }
            )
        return activations

    def _check_save_boundary(
        self,
        value: dict[str, Any],
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
    ) -> tuple[bool, bool]:
        saved = self._read()
        current = self._with_personality_binding(self._normalize(saved, routes), routes)
        specialist_changed = any(
            roles[role] != current[role] for role in MODEL_ROLE_OPERATIONS if role != "primary_chat"
        )
        if (isinstance(value.get("roles"), dict) and "vision" in value["roles"]
                and current["vision"] is None and _saved_vision_requested(saved)):
            specialist_changed = True  # An explicit clear must remove even an unresolvable binding.
        primary_changed = roles["primary_chat"] != current["primary_chat"]
        if self._personality_model is not None:
            snapshot = self._personality_model.snapshot()
            state = snapshot.state
            requested_max = value.get("personality_model_max_concurrency")
            current_max = (
                state.user_max_concurrency
                if state is not None
                else 1 if snapshot.expected_revision == 0 else None
            )
            concurrency_changed = requested_max is not None and (
                requested_max != current_max
            )
            if primary_changed and concurrency_changed:
                raise ValueError("Save the primary model and its concurrency separately.")
            primary_changed = primary_changed or concurrency_changed
            if primary_changed and specialist_changed:
                raise ValueError("Save the primary model and specialist models separately.")
        return primary_changed, specialist_changed

    def _commit_update(
        self,
        value: dict[str, Any],
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
    ) -> dict[str, Any]:
        if self._personality_model is None:
            self._persist_roles(value, roles)
            return self.get()
        primary_changed, specialist_changed = self._check_save_boundary(
            value, roles, routes
        )
        # The personality service is the sole primary authority. Do not follow
        # its durable switch with a second, fallible write to a legacy mirror.
        if primary_changed or "personality_model_expected_revision" in value:
            self._apply_personality_update(value, roles, routes)
        if specialist_changed:
            self._persist_roles(value, roles)
        return self.get()

    def _persist_roles(
        self,
        value: dict[str, Any],
        roles: dict[str, dict[str, Any] | None],
    ) -> None:
        saved = self._read(strict=True)
        requested = value.get("roles")
        if (saved is not None and (not isinstance(requested, dict) or "vision" not in requested)
                and _saved_vision_requested(saved)):
            # Saving speech or another role must not grant a new recipient access to images.
            roles = {**roles, "vision": saved["roles"]["vision"]}
        primary = roles["primary_chat"]
        self._write(
            {
                "schema_version": "1.0",
                "channel_id": primary["channel_id"] if primary else None,
                "model_id": primary["model_id"] if primary else None,
                "roles": roles,
            }
        )

    def _result(
        self,
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
    ) -> dict[str, Any]:
        primary = roles["primary_chat"]
        snapshot = self._personality_model.snapshot() if self._personality_model is not None else None
        primary_runnable = (
            snapshot.route_selectable is True
            if snapshot is not None
            else self._binding_runnable("primary_chat", primary, routes)
        )
        runnable_primary = primary if primary_runnable else None
        result = {
            "schema_version": "1.0",
            "roles": roles,
            "routes": routes,
            "configured_selected": self._route_only(primary),
            # Compatibility for older native/sidecar callers. Only publish a
            # route here when the primary model can actually be invoked.
            "selected": self._route_only(runnable_primary),
        }
        if self._personality_model is not None:
            assert snapshot is not None
            state = snapshot.state
            configured = state.binding.model_dump() if state is not None else None
            result["configured_selected"] = configured
            result["personality_model"] = {
                "status": snapshot.status.value,
                "failure_reason": (
                    snapshot.failure_reason.value
                    if snapshot.failure_reason is not None
                    else None
                ),
                "revision": snapshot.expected_revision,
                "binding": configured,
                "generation": state.generation if state is not None else None,
                "user_max_concurrency": (
                    state.user_max_concurrency if state is not None else 1
                ),
                "probed_capacity": (
                    state.capacity_probe.probed_capacity
                    if state is not None
                    else None
                ),
                "probe_status": (
                    state.capacity_probe.status.value if state is not None else None
                ),
                "effective_capacity": (
                    state.effective_capacity if state is not None else 1
                ),
            }
        return result

    def _with_personality_binding(
        self,
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
    ) -> dict[str, dict[str, Any] | None]:
        if self._personality_model is None:
            return roles
        snapshot = self._personality_model.read(routes=routes)
        values = dict(roles)
        if (
            snapshot.status != PersonalityModelReadStatus.READY
            or snapshot.binding is None
        ):
            values["primary_chat"] = None
            return values
        binding = {
            "enabled": True,
            "channel_id": snapshot.binding.channel_id,
            "model_id": snapshot.binding.model_id,
        }
        values["primary_chat"] = binding
        return values

    def _apply_personality_update(
        self,
        value: dict[str, Any],
        roles: dict[str, dict[str, Any] | None],
        routes: list[dict[str, Any]],
    ) -> None:
        service = self._personality_model
        if service is None:
            return
        primary = roles.get("primary_chat")
        if primary is None:
            raise ValueError("A unique personality model is required.")
        snapshot = service.snapshot()
        actual_revision = snapshot.revision or 0
        requested_revision = value.get(
            "personality_model_expected_revision",
            actual_revision,
        )
        if not isinstance(requested_revision, int) or isinstance(
            requested_revision,
            bool,
        ):
            raise ValueError("Personality model revision must be an integer.")
        next_binding = PersonalityModelBinding(
            channel_id=str(primary["channel_id"]),
            model_id=str(primary["model_id"]),
        )
        if snapshot.binding != next_binding:
            outcome = service.switch_model(
                next_binding,
                expected_revision=requested_revision,
                routes=routes,
            )
            if outcome.kind not in {
                SwitchOutcomeKind.ACTIVATED,
                SwitchOutcomeKind.UNCHANGED,
            }:
                raise ValueError(
                    f"Personality model switch failed: {outcome.kind.value}."
                )
            snapshot = outcome.snapshot
            actual_revision = snapshot.revision or 0
        elif requested_revision != actual_revision:
            raise ValueError("Personality model settings changed; reload and retry.")

        requested_max = value.get("personality_model_max_concurrency")
        if requested_max is None:
            return
        outcome = service.set_user_max_concurrency(
            requested_max,
            expected_revision=actual_revision,
            routes=routes,
        )
        if outcome.kind not in {
            ConcurrencyOutcomeKind.UPDATED,
            ConcurrencyOutcomeKind.UNCHANGED,
        }:
            raise ValueError(
                f"Personality model concurrency update failed: {outcome.kind.value}."
            )

    @classmethod
    def _binding_runnable(
        cls,
        role: str,
        binding: dict[str, Any] | None,
        routes: list[dict[str, Any]],
    ) -> bool:
        if binding is None or not binding.get("enabled", True):
            return False
        route = cls._find_route(role, binding, routes)
        return route is not None and cls._route_selectable(route)

    @staticmethod
    def _route_selectable(route: dict[str, Any]) -> bool:
        return bool(route.get("selectable", route.get("enabled", False)))

    @staticmethod
    def _binding_route(value: Any) -> tuple[str, str] | None:
        if not isinstance(value, dict):
            return None
        channel_id = value.get("channel_id")
        model_id = value.get("model_id")
        if not isinstance(channel_id, str) or not isinstance(model_id, str):
            return None
        return channel_id, model_id

    @staticmethod
    def _find_route(
        role: str,
        binding: dict[str, Any],
        routes: list[dict[str, Any]],
    ) -> dict[str, Any] | None:
        operation = MODEL_ROLE_OPERATIONS[role]
        return next(
            (
                route
                for route in routes
                if route.get("channel_id") == binding.get("channel_id")
                and route.get("model_id") == binding.get("model_id")
                and operation in route.get("operations", [])
            ),
            None,
        )

    @staticmethod
    def _legacy_primary(value: dict[str, Any] | None) -> dict[str, Any] | None:
        if not isinstance(value, dict):
            return None
        if isinstance(value.get("channel_id"), str) and isinstance(
            value.get("model_id"), str
        ):
            return {
                "channel_id": value["channel_id"],
                "model_id": value["model_id"],
            }
        selected = value.get("selected")
        return selected if isinstance(selected, dict) else None

    @staticmethod
    def _route_only(value: dict[str, Any] | None) -> dict[str, str] | None:
        if value is None:
            return None
        return {
            "channel_id": str(value["channel_id"]),
            "model_id": str(value["model_id"]),
        }

    @classmethod
    def _matching_binding(
        cls,
        value: dict[str, Any] | None,
        routes: list[dict[str, Any]],
        operation: str,
        *,
        enabled: bool,
        require_runnable: bool = True,
    ) -> dict[str, Any] | None:
        if not isinstance(value, dict):
            return None
        match = next(
            (
                route
                for route in routes
                if route.get("channel_id") == value.get("channel_id")
                and route.get("model_id") == value.get("model_id")
                and operation in route.get("operations", [])
                and (
                    not require_runnable
                    or route.get("selectable", route.get("enabled", False))
                )
            ),
            None,
        )
        if match is None:
            return None
        binding = {
            "enabled": enabled,
            "channel_id": match["channel_id"],
            "model_id": match["model_id"],
        }
        return binding

    @classmethod
    def _first_binding(
        cls,
        routes: list[dict[str, Any]],
        operation: str,
        *,
        enabled: bool,
    ) -> dict[str, Any] | None:
        match = next(
            (
                route
                for route in routes
                if operation in route.get("operations", [])
                and route.get("selectable", route.get("enabled", False))
            ),
            None,
        )
        return cls._matching_binding(match, routes, operation, enabled=enabled)

    @classmethod
    def _preferred_local_binding(
        cls,
        routes: list[dict[str, Any]],
        operation: str,
        model_id: str,
        *,
        enabled: bool,
    ) -> dict[str, Any] | None:
        match = next(
            (
                route
                for route in routes
                if route.get("provider_id") == "local"
                and route.get("model_id") == model_id
                and operation in route.get("operations", [])
                and route.get("selectable", route.get("enabled", False))
            ),
            None,
        )
        return cls._matching_binding(match, routes, operation, enabled=enabled)

    def _read(self, *, strict: bool = False) -> dict[str, Any] | None:
        try:
            value = json.loads(self._path.read_text(encoding="utf-8"), object_pairs_hook=_unique_role_object)
        except FileNotFoundError:
            return None
        except (OSError, ValueError, RecursionError):
            value = None
        if (isinstance(value, dict) and value.get("schema_version", "1.0") == "1.0"
                and isinstance(value.get("roles", {}), dict)):
            return value
        if strict:
            raise _UnreadableRoleSettings("模型角色配置无法读取，请先恢复配置；原设置未覆盖。")
        return None

    def _write(self, value: dict[str, Any]) -> None:
        self._path.parent.mkdir(parents=True, exist_ok=True)
        temporary = self._path.with_name(f".{self._path.name}.{uuid4().hex}.tmp")
        try:
            with temporary.open("w", encoding="utf-8", newline="\n") as file:
                json.dump(value, file, ensure_ascii=False, indent=2)
                file.write("\n")
                file.flush()
                os.fsync(file.fileno())
            os.replace(temporary, self._path)
        finally:
            temporary.unlink(missing_ok=True)


class ModelRoleStatus:
    """Event-driven status cache; reading it never invokes or probes a model."""

    def __init__(self, settings: ModelRoleSettings) -> None:
        self._settings = settings
        self._lock = threading.RLock()
        self._active: dict[str, dict[str, Any]] = {}
        self._history: dict[str, dict[str, Any]] = {}

    def begin(
        self,
        role: str,
        operation: str,
        channel_id: str,
        model_id: str,
    ) -> str:
        token = uuid4().hex
        record = {
            "token": token,
            "state": "running",
            "role": role,
            "operation": operation,
            "channel_id": channel_id,
            "model_id": model_id,
            "started_at": _utc_now(),
        }
        with self._lock:
            self._active[token] = record
            history = dict(self._history.get(role, {}))
            history["last_invoked_at"] = record["started_at"]
            self._history[role] = history
        return token

    def finish(
        self,
        token: str,
        *,
        succeeded: bool,
        error_code: str | None = None,
    ) -> None:
        with self._lock:
            active = self._active.pop(token, None)
            if active is None:
                return
            role = str(active["role"])
            history = dict(self._history.get(role, {}))
            timestamp = _utc_now()
            if succeeded:
                history["last_succeeded_at"] = timestamp
                history["last_error_code"] = None
            else:
                history["last_failed_at"] = timestamp
                history["last_error_code"] = error_code or "model.invocation_failed"
            self._history[role] = history

    def snapshot(self, runtime_health: dict[str, Any]) -> dict[str, Any]:
        settings = self._settings.get()
        configured = settings["roles"]
        configured_routes = settings["routes"]
        channels = runtime_health.get("channels", {})
        with self._lock:
            active = max(
                self._active.values(),
                key=lambda item: str(item["started_at"]),
                default=None,
            )
            history = {key: dict(value) for key, value in self._history.items()}
        roles: dict[str, Any] = {}
        for role in MODEL_ROLE_OPERATIONS:
            binding = configured.get(role)
            item: dict[str, Any] = {
                "enabled": bool(binding and binding.get("enabled", True)),
                "channel_id": binding.get("channel_id") if binding else None,
                "model_id": binding.get("model_id") if binding else None,
                "availability": "unconfigured",
                "loaded": None,
                "last_invoked_at": None,
                "last_succeeded_at": None,
                "last_failed_at": None,
                "last_error_code": None,
                **history.get(role, {}),
            }
            if role == "vision" and settings.get("vision_binding_problem"):
                item["enabled"] = settings["vision_binding_problem"] == "binding_unavailable"
                item["availability"] = "unavailable"
            elif binding is not None and not binding.get("enabled", True):
                item["availability"] = "disabled"
            elif binding is not None:
                route = ModelRoleSettings._find_route(
                    role,
                    binding,
                    configured_routes,
                )
                if route is None:
                    item["availability"] = "unavailable"
                elif route.get("credential_ready") is False:
                    item["availability"] = "credential_missing"
                elif not route.get(
                    "enabled",
                    route.get("selectable", False),
                ):
                    item["availability"] = "channel_disabled"
                elif not ModelRoleSettings._route_selectable(route):
                    item["availability"] = "unavailable"
                else:
                    channel_health = channels.get(binding["channel_id"], {})
                    status = str(channel_health.get("status", "unavailable"))
                    item["availability"] = (
                        "ready" if status in {"ready", "healthy"} else "unavailable"
                    )
                    model_health = channel_health.get("models", {}).get(
                        binding["model_id"], {}
                    )
                    if model_health.get("available") is False:
                        item["availability"] = "unavailable"
                    loaded = model_health.get("loaded")
                    item["loaded"] = loaded if isinstance(loaded, bool) else None
            roles[role] = item
        activity = (
            {
                key: active.get(key)
                for key in (
                    "state",
                    "role",
                    "operation",
                    "channel_id",
                    "model_id",
                    "started_at",
                )
            }
            if active is not None
            else {
                "state": "idle",
                "role": None,
                "operation": None,
                "channel_id": None,
                "model_id": None,
                "started_at": None,
            }
        )
        return {
            "schema_version": "1.0",
            "captured_at": _utc_now(),
            "runtime": {
                "status": runtime_health.get("status", "unavailable"),
                "generation": runtime_health.get("generation"),
            },
            "activity": activity,
            "roles": roles,
        }
