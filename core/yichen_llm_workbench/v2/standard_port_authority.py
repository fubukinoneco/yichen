from __future__ import annotations

import weakref
from threading import RLock
from types import MappingProxyType

from .contracts import canonical_sha256
from .standard_port_contracts import (
    ControlTaskScope,
    StandardControlCallerGrant,
    StandardPortAuthorizationError,
    StandardPortError,
    StandardTaskCallerGrant,
)


_EVIDENCE_ISSUER = object()


class StandardPortAuthorityConfigurationError(RuntimeError):
    pass


class _StandardPortEvidence:
    __slots__ = ("_capability_ref", "_sealed", "__weakref__")

    def __init__(self, *, _issuer: object, capability_ref: str) -> None:
        object.__setattr__(self, "_sealed", False)
        if _issuer is not _EVIDENCE_ISSUER:
            raise TypeError("standard-port evidence must be issued by its registry")
        self._capability_ref = capability_ref
        object.__setattr__(self, "_sealed", True)

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise TypeError("standard-port evidence is immutable")
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("standard-port evidence cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("standard-port evidence cannot be copied")

    def __reduce__(self):
        raise TypeError("standard-port evidence cannot be serialized")

    def __reduce_ex__(self, protocol):
        del protocol
        raise TypeError("standard-port evidence cannot be serialized")


class StandardTaskPortEvidence(_StandardPortEvidence):
    """Opaque authority held by one future Task gateway or a bounded test caller."""

    __slots__ = ()


class StandardControlPortEvidence(_StandardPortEvidence):
    """Opaque authority held by one future Control gateway or a bounded test caller."""

    __slots__ = ()


class StandardPortAuthorityRegistry:
    """One-use management registry for caller grants bound to one kernel."""

    __slots__ = (
        "_bound_management_coordinator_ref",
        "_bound_kernel_ref",
        "_control_grants",
        "_lock",
        "_registry_sha256",
        "_sealed",
        "_task_grants",
        "__weakref__",
    )

    def __init__(self) -> None:
        object.__setattr__(self, "_sealed", False)
        self._lock = RLock()
        self._task_grants: dict[
            StandardTaskPortEvidence,
            StandardTaskCallerGrant,
        ] | MappingProxyType = {}
        self._control_grants: dict[
            StandardControlPortEvidence,
            StandardControlCallerGrant,
        ] | MappingProxyType = {}
        self._registry_sha256: str | None = None
        self._bound_kernel_ref: weakref.ReferenceType[object] | None = None
        self._bound_management_coordinator_ref: (
            weakref.ReferenceType[object] | None
        ) = None

    def __setattr__(self, name: str, value: object) -> None:
        if getattr(self, "_sealed", False):
            raise StandardPortAuthorityConfigurationError(
                "standard-port authority registry is sealed"
            )
        object.__setattr__(self, name, value)

    def __copy__(self):
        raise TypeError("standard-port authority registry cannot be copied")

    def __deepcopy__(self, memo):
        del memo
        raise TypeError("standard-port authority registry cannot be copied")

    def __reduce__(self):
        raise TypeError("standard-port authority registry cannot be serialized")

    def __reduce_ex__(self, protocol):
        del protocol
        raise TypeError("standard-port authority registry cannot be serialized")

    def _new_capability_ref(self, *, kind: str, grant: object, ordinal: int) -> str:
        return f"standard-{kind}:{canonical_sha256({'kind': kind, 'ordinal': ordinal, 'grant': grant.model_dump(mode='json')})}"

    def register_task(
        self,
        grant: StandardTaskCallerGrant,
    ) -> StandardTaskPortEvidence:
        with self._lock:
            if self._sealed or type(grant) is not StandardTaskCallerGrant:
                raise StandardPortAuthorityConfigurationError(
                    "task grant registration is invalid or closed"
                )
            grants = self._task_grants
            assert isinstance(grants, dict)
            evidence = StandardTaskPortEvidence(
                _issuer=_EVIDENCE_ISSUER,
                capability_ref=self._new_capability_ref(
                    kind="task",
                    grant=grant,
                    ordinal=len(grants),
                ),
            )
            grants[evidence] = grant
            return evidence

    def register_control(
        self,
        grant: StandardControlCallerGrant,
    ) -> StandardControlPortEvidence:
        with self._lock:
            if self._sealed or type(grant) is not StandardControlCallerGrant:
                raise StandardPortAuthorityConfigurationError(
                    "control grant registration is invalid or closed"
                )
            grants = self._control_grants
            assert isinstance(grants, dict)
            evidence = StandardControlPortEvidence(
                _issuer=_EVIDENCE_ISSUER,
                capability_ref=self._new_capability_ref(
                    kind="control",
                    grant=grant,
                    ordinal=len(grants),
                ),
            )
            grants[evidence] = grant
            return evidence

    def _current_registry_sha256(self) -> str:
        def entries(grants) -> list[dict[str, object]]:
            return sorted(
                (
                    {
                        "capability_ref": evidence._capability_ref,
                        "grant": grant.model_dump(mode="json"),
                    }
                    for evidence, grant in grants.items()
                ),
                key=lambda item: str(item["capability_ref"]),
            )

        return canonical_sha256(
            {
                "kind": "workbench-standard-port-authority-registry.v1",
                "task": entries(self._task_grants),
                "control": entries(self._control_grants),
            }
        )

    def seal(self) -> "StandardPortAuthorityRegistry":
        with self._lock:
            if self._sealed:
                raise StandardPortAuthorityConfigurationError(
                    "standard-port authority registry is already sealed"
                )
            object.__setattr__(
                self,
                "_task_grants",
                MappingProxyType(dict(self._task_grants)),
            )
            object.__setattr__(
                self,
                "_control_grants",
                MappingProxyType(dict(self._control_grants)),
            )
            object.__setattr__(
                self,
                "_registry_sha256",
                self._current_registry_sha256(),
            )
            object.__setattr__(self, "_sealed", True)
            return self

    @property
    def registry_sha256(self) -> str:
        with self._lock:
            if (
                not self._sealed
                or self._registry_sha256 is None
            ):
                raise StandardPortAuthorityConfigurationError(
                    "standard-port authority registry is not sealed"
                )
            return self._registry_sha256

    def _bind_kernel(self, kernel: object) -> None:
        with self._lock:
            _ = self.registry_sha256
            if self._bound_kernel_ref is not None:
                raise StandardPortAuthorityConfigurationError(
                    "standard-port authority registry is already bound"
                )
            object.__setattr__(self, "_bound_kernel_ref", weakref.ref(kernel))

    def _bind_management_coordinator(self, coordinator: object) -> None:
        """Bind one stable host owner without weakening per-kernel evidence."""

        with self._lock:
            _ = self.registry_sha256
            current = (
                self._bound_management_coordinator_ref()
                if self._bound_management_coordinator_ref is not None
                else None
            )
            if current is not None and current is not coordinator:
                raise StandardPortAuthorityConfigurationError(
                    "standard-port authority has another management coordinator"
                )
            if current is None:
                object.__setattr__(
                    self,
                    "_bound_management_coordinator_ref",
                    weakref.ref(coordinator),
                )

    def is_exact_for_management_coordinator(self, coordinator: object) -> bool:
        with self._lock:
            try:
                _ = self.registry_sha256
            except StandardPortAuthorityConfigurationError:
                return False
            return bool(
                self._bound_management_coordinator_ref is not None
                and self._bound_management_coordinator_ref() is coordinator
            )

    def task_registration_is_exact(
        self,
        evidence: StandardTaskPortEvidence,
        grant: StandardTaskCallerGrant,
    ) -> bool:
        with self._lock:
            try:
                _ = self.registry_sha256
            except StandardPortAuthorityConfigurationError:
                return False
            return bool(
                type(evidence) is StandardTaskPortEvidence
                and type(grant) is StandardTaskCallerGrant
                and self._task_grants.get(evidence) == grant
            )

    def control_registration_is_exact(
        self,
        evidence: StandardControlPortEvidence,
        grant: StandardControlCallerGrant,
    ) -> bool:
        with self._lock:
            try:
                _ = self.registry_sha256
            except StandardPortAuthorityConfigurationError:
                return False
            return bool(
                type(evidence) is StandardControlPortEvidence
                and type(grant) is StandardControlCallerGrant
                and self._control_grants.get(evidence) == grant
            )

    def is_exact_for(self, kernel: object) -> bool:
        with self._lock:
            try:
                _ = self.registry_sha256
            except StandardPortAuthorityConfigurationError:
                return False
            return bool(
                self._bound_kernel_ref is not None
                and self._bound_kernel_ref() is kernel
            )

    def _preflight_terminal_retirement(
        self,
        kernel: object,
        *,
        retirement_capability: object,
    ) -> None:
        validate = getattr(
            kernel,
            "_validate_terminal_retirement_capability",
            None,
        )
        if not callable(validate):
            raise StandardPortAuthorityConfigurationError(
                "standard-port retirement lacks kernel authority"
            )
        validate(
            retirement_capability,
            component="standard_port_authority",
        )
        if (
            getattr(kernel, "_standard_port_authority", None) is not self
            or not self.is_exact_for(kernel)
        ):
            raise StandardPortAuthorityConfigurationError(
                "standard-port retirement authority is foreign"
            )

    def _retire_terminal_kernel(
        self,
        kernel: object,
        *,
        retirement_capability: object,
    ) -> None:
        """Make every issued evidence dormant before root publication ends."""

        with self._lock:
            self._preflight_terminal_retirement(
                kernel,
                retirement_capability=retirement_capability,
            )
            object.__setattr__(self, "_bound_kernel_ref", None)
            if self.is_exact_for(kernel):
                raise StandardPortAuthorityConfigurationError(
                    "standard-port terminal retirement was incomplete"
                )

    @staticmethod
    def _unauthorized() -> StandardPortAuthorizationError:
        return StandardPortAuthorizationError(
            StandardPortError(
                code="standard_port_unauthorized",
                message="The standard-port authority evidence is invalid.",
                retryable=False,
            )
        )

    def resolve_task(
        self,
        evidence: StandardTaskPortEvidence,
        *,
        kernel: object,
    ) -> StandardTaskCallerGrant:
        with self._lock:
            if (
                not self.is_exact_for(kernel)
                or type(evidence) is not StandardTaskPortEvidence
            ):
                raise self._unauthorized()
            grant = self._task_grants.get(evidence)
            if type(grant) is not StandardTaskCallerGrant:
                raise self._unauthorized()
            return grant

    def resolve_control(
        self,
        evidence: StandardControlPortEvidence,
        *,
        kernel: object,
    ) -> StandardControlCallerGrant:
        with self._lock:
            if (
                not self.is_exact_for(kernel)
                or type(evidence) is not StandardControlPortEvidence
            ):
                raise self._unauthorized()
            grant = self._control_grants.get(evidence)
            if type(grant) is not StandardControlCallerGrant:
                raise self._unauthorized()
            return grant

    def resolve_management_control(
        self,
        evidence: StandardControlPortEvidence,
        *,
        coordinator: object,
    ) -> StandardControlCallerGrant:
        """Resolve only management-scoped evidence for the stable host surface."""

        with self._lock:
            if (
                not self.is_exact_for_management_coordinator(coordinator)
                or type(evidence) is not StandardControlPortEvidence
            ):
                raise self._unauthorized()
            grant = self._control_grants.get(evidence)
            if (
                type(grant) is not StandardControlCallerGrant
                or not grant.authenticated
                or grant.task_scope is not ControlTaskScope.WORKBENCH_MANAGEMENT
            ):
                raise self._unauthorized()
            return grant


__all__ = [
    "StandardControlPortEvidence",
    "StandardPortAuthorityConfigurationError",
    "StandardPortAuthorityRegistry",
    "StandardTaskPortEvidence",
]
