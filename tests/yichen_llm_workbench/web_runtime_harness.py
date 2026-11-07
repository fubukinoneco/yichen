from __future__ import annotations

import hashlib
import hmac
import secrets
import threading
from dataclasses import dataclass
from types import SimpleNamespace
from typing import Any, Literal, Mapping

import core.yichen_llm_workbench.v2.tools.web as web_tools_module
from core.yichen_llm_workbench.search import WebSearchService
from core.yichen_llm_workbench.v2.config import WorkbenchV2Settings
from core.yichen_llm_workbench.v2.contracts import canonical_json_bytes
from core.yichen_llm_workbench.v2.credential_store import (
    CredentialNotConfigured,
    CredentialStore,
)
from core.yichen_llm_workbench.v2.store import TaskExecutionStore
from core.yichen_llm_workbench.v2.tools.execution_gateway import (
    ToolBackendOutcome,
    ToolBackendRequest,
    ToolGatewayDormantError,
)
from core.yichen_llm_workbench.v2.tools.execution_context import (
    ToolBackendExecutionContext,
)
from core.yichen_llm_workbench.v2.tools.web import (
    B03DurableWebToolAttemptRepository,
    WEB_OPEN_DESCRIPTOR_REF,
    WEB_SEARCH_DESCRIPTOR_REF,
    WebAttemptTransitionKind,
    WebToolAttemptRecord,
    WebToolExecutionBackend as ProductionWebToolExecutionBackend,
)
from core.yichen_llm_workbench.web_open import WebOpenService


class _TestWebAttemptDomainAuthority:
    __slots__ = (
        "authority_ref",
        "domain",
        "execution_id",
        "root_binding_sha256",
        "writer_epoch",
        "_secret",
    )

    def __init__(self, store: TaskExecutionStore, execution_id: str) -> None:
        self.execution_id = execution_id
        self.domain = "test"
        self.root_binding_sha256 = web_tools_module._web_store_root_binding_sha256(
            store,
            execution_id,
        )
        nonce = secrets.token_hex(32)
        self.authority_ref = f"workbench.web-attempt.test-writer:{nonce}"
        self.writer_epoch = f"workbench.web-attempt.test-epoch:{nonce}"
        self._secret = secrets.token_bytes(32)

    def sign(self, values: Mapping[str, object]) -> str:
        return hmac.new(
            self._secret,
            canonical_json_bytes(dict(values)),
            hashlib.sha256,
        ).hexdigest()

    def verify(self, values: Mapping[str, object], signature: str) -> bool:
        return hmac.compare_digest(self.sign(values), signature)


@dataclass(frozen=True, slots=True)
class _TestGatewayDispatchCapability:
    domain: Literal["gateway"]
    authority: object
    gateway: object


class WebToolExecutionBackend(ProductionWebToolExecutionBackend):
    """Tests-only backend; its dispatch token never enters the shipping module."""

    def __init__(
        self,
        *,
        descriptor_ref: str,
        repository: object,
        search_service: WebSearchService | None = None,
        open_service: WebOpenService | None = None,
        clock=None,
        fault_injector=None,
        gateway_only: bool = False,
    ) -> None:
        if descriptor_ref not in {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}:
            raise ValueError("unknown managed web descriptor")
        if descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF and search_service is None:
            raise ToolGatewayDormantError("web.search service is not composed")
        if descriptor_ref == WEB_OPEN_DESCRIPTOR_REF and open_service is None:
            raise ToolGatewayDormantError("web.open service is not composed")
        self.descriptor_ref = descriptor_ref
        self._repository = repository
        self._search_service = search_service
        self._open_service = open_service
        self._clock = clock or (lambda: 100)
        self._fault_injector = fault_injector
        self._owner_epoch = f"test-web-backend:{secrets.token_hex(32)}"
        self._runtime_identity_authority = None
        self._composition_sha256 = None
        self._test_dispatch_capability = object()
        self._gateway_only = gateway_only

    def _verify_dispatch_capability(self, capability: object) -> None:
        if capability is not self._test_dispatch_capability:
            raise ToolGatewayDormantError(
                "test web backend lacks its exact dispatch capability"
            )

    def query(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        if self._gateway_only:
            return super().query(request, context=context)
        return self._query_impl(
            request,
            context=context,
            _dispatch_capability=self._test_dispatch_capability,
        )

    def execute(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome:
        if self._gateway_only:
            return super().execute(request, context=context)
        return self._execute_impl(
            request,
            context=context,
            _dispatch_capability=self._test_dispatch_capability,
        )

    def reconcile(
        self,
        request: ToolBackendRequest,
        *,
        context: ToolBackendExecutionContext,
    ) -> ToolBackendOutcome | None:
        if self._gateway_only:
            return super().reconcile(request, context=context)
        return self._reconcile_impl(
            request,
            context=context,
            _dispatch_capability=self._test_dispatch_capability,
        )


class GatewayOnlyTestWebToolExecutionBackend(WebToolExecutionBackend):
    def __init__(self, **kwargs: Any) -> None:
        super().__init__(gateway_only=True, **kwargs)


class _TestRuntimeAuthority:
    authority_ref = "tests.web.nonphysical-runtime.v1"

    def __init__(
        self,
        *,
        repository: object,
        search_backend: WebToolExecutionBackend,
        open_backend: WebToolExecutionBackend,
        search_service: WebSearchService,
        open_service: WebOpenService,
        credential_store: CredentialStore | None,
        credential_receipt_ref: str,
        credential_revision: int,
        direct_dispatch_allowed: bool,
    ) -> None:
        self._repository = repository
        self._search_backend = search_backend
        self._open_backend = open_backend
        self._search_service = search_service
        self._open_service = open_service
        self._credential_store = credential_store
        self._credential_receipt_ref = credential_receipt_ref
        self._credential_revision = credential_revision
        self._direct_dispatch_allowed = direct_dispatch_allowed
        self._search_facts = search_service.freeze_management_configuration()
        self._open_facts = open_service.management_readiness_facts()
        self._exact_components = web_tools_module._exact_web_runtime_components(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
        )
        self._descriptor_sha256_by_ref: dict[str, str] = {}
        self._composition = None
        self._gateway = None
        self._gateway_capability = None

    def attach(self, composition: "WebRuntimeComposition") -> None:
        self._composition = composition
        self._search_backend._runtime_identity_authority = self
        self._open_backend._runtime_identity_authority = self
        self._search_backend._composition_sha256 = composition.composition_sha256
        self._open_backend._composition_sha256 = composition.composition_sha256

    def _binding(self, composition: "WebRuntimeComposition"):
        self._validate(composition)
        capability = SimpleNamespace(
            factory_kind="test",
            management_root=None,
            credential_store=self._credential_store,
            control_settings=None,
            finalization_authority=None,
            direct_dispatch_allowed=self._direct_dispatch_allowed,
        )
        return SimpleNamespace(
            capability=capability,
            descriptor_sha256_by_ref=self._descriptor_sha256_by_ref,
            repository=self._repository,
            search_backend=self._search_backend,
            open_backend=self._open_backend,
        )

    def _validate(self, composition: "WebRuntimeComposition") -> None:
        try:
            current_components = web_tools_module._exact_web_runtime_components(
                repository=composition.repository,
                search_backend=composition.search_backend,
                open_backend=composition.open_backend,
            )
        except Exception as error:
            raise ToolGatewayDormantError(
                "web runtime component identity changed"
            ) from error
        try:
            search_facts = self._search_service.management_configuration_facts()
            open_facts = self._open_service.management_readiness_facts()
        except Exception as error:
            raise ToolGatewayDormantError(
                "web runtime configuration is no longer ready"
            ) from error
        if (
            composition is not self._composition
            or composition.repository is not self._repository
            or composition.search_backend is not self._search_backend
            or composition.open_backend is not self._open_backend
            or len(current_components) != len(self._exact_components)
            or any(
                current is not frozen
                for current, frozen in zip(
                    current_components,
                    self._exact_components,
                    strict=True,
                )
            )
            or search_facts != self._search_facts
            or open_facts != self._open_facts
            or self._search_backend._runtime_identity_authority is not self
            or self._open_backend._runtime_identity_authority is not self
            or self._search_backend._composition_sha256
            != composition.composition_sha256
            or self._open_backend._composition_sha256
            != composition.composition_sha256
        ):
            raise ToolGatewayDormantError("web runtime component identity changed")
        if self._credential_store is not None:
            backend_id = self._search_service._settings.backend.value
            projection = self._credential_store.describe_native_search(backend_id)
            if (
                projection.credential_ref != self._credential_receipt_ref
                or projection.generation != self._credential_revision
            ):
                raise ToolGatewayDormantError(
                    "web runtime credential revision changed after freeze"
                )

    def _bind_descriptors(self, composition, descriptors) -> None:
        self._validate(composition)
        digests = {item.descriptor_ref: item.descriptor_sha256 for item in descriptors}
        if set(digests) != {WEB_SEARCH_DESCRIPTOR_REF, WEB_OPEN_DESCRIPTOR_REF}:
            raise ToolGatewayDormantError("web descriptor binding is incomplete")
        if self._descriptor_sha256_by_ref and self._descriptor_sha256_by_ref != digests:
            raise ToolGatewayDormantError("web descriptors were rebound")
        self._descriptor_sha256_by_ref.update(digests)

    def verify_backend_identity(self, *, descriptor, backend: object) -> bool:
        expected = (
            self._search_backend
            if descriptor.descriptor_ref == WEB_SEARCH_DESCRIPTOR_REF
            else self._open_backend
            if descriptor.descriptor_ref == WEB_OPEN_DESCRIPTOR_REF
            else None
        )
        return bool(
            expected is backend
            and descriptor.origin.managed_asset_refs
            == (f"web-composition:{self._composition.composition_sha256}",)
            and self._descriptor_sha256_by_ref.get(descriptor.descriptor_ref)
            == descriptor.descriptor_sha256
        )

    def verify_gateway_binding(self, *, gateway, ledger, backends, authority_map):
        del ledger
        if (
            self._gateway is not None
            or backends.get(WEB_SEARCH_DESCRIPTOR_REF) is not self._search_backend
            or backends.get(WEB_OPEN_DESCRIPTOR_REF) is not self._open_backend
            or authority_map.get("workbench.web.execution") is not self
            or not self._descriptor_sha256_by_ref
        ):
            return None
        capability = _TestGatewayDispatchCapability(
            domain="gateway",
            authority=self,
            gateway=gateway,
        )
        self._gateway = gateway
        self._gateway_capability = capability
        return capability

    def revoke_gateway_for_recovery(self, gateway: object) -> None:
        """Model process loss without allowing two dispatch owners."""

        if gateway is not self._gateway:
            raise ToolGatewayDormantError("web recovery gateway is not the current owner")
        self._gateway = None
        self._gateway_capability = None

    def _invoke_gateway_backend(
        self,
        *,
        gateway,
        backend,
        operation: Literal["query", "execute", "reconcile"],
        request: ToolBackendRequest,
        context: ToolBackendExecutionContext,
        dispatch_capability,
    ) -> ToolBackendOutcome | None:
        if (
            gateway is not self._gateway
            or dispatch_capability is not self._gateway_capability
            or backend not in {self._search_backend, self._open_backend}
        ):
            raise ToolGatewayDormantError(
                "test web backend dispatch lacks its exact gateway"
            )
        method = getattr(backend, f"_{operation}_impl")
        return method(
            request,
            context=context,
            _dispatch_capability=backend._test_dispatch_capability,
        )


@dataclass(slots=True)
class WebRuntimeComposition:
    repository: object
    search_backend: WebToolExecutionBackend
    open_backend: WebToolExecutionBackend
    composition_sha256: str
    _authority: _TestRuntimeAuthority

    @property
    def backend_identity_authority(self) -> _TestRuntimeAuthority:
        self._authority._validate(self)
        return self._authority

    def validate(self) -> None:
        self._authority._validate(self)


class WebRuntimeTestFactory:
    """Independent non-shipping harness; no production issuer or I/O capability."""

    _authorities: dict[
        tuple[str, str],
        _TestWebAttemptDomainAuthority,
    ] = {}
    _authority_lock = threading.RLock()

    def __init__(self, *, store: TaskExecutionStore, execution_id: str) -> None:
        if type(store) is not TaskExecutionStore or not execution_id:
            raise ValueError("web test factory requires one exact B03 task root")
        self._store = store
        self._execution_id = execution_id
        root_binding = web_tools_module._web_store_root_binding_sha256(
            store,
            execution_id,
        )
        key = (execution_id, root_binding)
        with self._authority_lock:
            authority = self._authorities.get(key)
            if authority is None:
                authority = _TestWebAttemptDomainAuthority(store, execution_id)
                self._authorities[key] = authority
        self._domain_authority = authority

    def create_repository(self) -> B03DurableWebToolAttemptRepository:
        repository = object.__new__(B03DurableWebToolAttemptRepository)
        repository.store = self._store
        repository.execution_id = self._execution_id
        repository._domain_authority = self._domain_authority
        repository.test_only = True
        repository._max_cas_retries = 16
        repository._lock = threading.RLock()
        return repository

    def signed_snapshot_payload(
        self,
        *,
        record: WebToolAttemptRecord,
        transition_kind: WebAttemptTransitionKind,
        expected_record_sha256: str | None,
    ) -> dict[str, object]:
        return web_tools_module._B12WebToolAttemptSnapshotFact.create_signed(
            authority=self._domain_authority,
            transition_kind=transition_kind,
            expected_record_sha256=expected_record_sha256,
            record=record,
        ).model_dump(mode="json")

    def create_composition(
        self,
        *,
        search_service: WebSearchService,
        open_service: WebOpenService,
        backend_fault_injector=None,
        clock=None,
        credential_revision: int = 0,
        credential_receipt_ref: str = "test-only-credential",
        credential_store: CredentialStore | None = None,
        settings: WorkbenchV2Settings | None = None,
        allow_direct_dispatch: bool = True,
    ) -> WebRuntimeComposition:
        del settings
        repository = self.create_repository()
        backend_type = (
            WebToolExecutionBackend
            if allow_direct_dispatch
            else GatewayOnlyTestWebToolExecutionBackend
        )
        search_backend = backend_type(
            descriptor_ref=WEB_SEARCH_DESCRIPTOR_REF,
            repository=repository,
            search_service=search_service,
            clock=clock,
            fault_injector=backend_fault_injector,
        )
        open_backend = backend_type(
            descriptor_ref=WEB_OPEN_DESCRIPTOR_REF,
            repository=repository,
            open_service=open_service,
            clock=clock,
            fault_injector=backend_fault_injector,
        )
        authority = _TestRuntimeAuthority(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
            search_service=search_service,
            open_service=open_service,
            credential_store=credential_store,
            credential_receipt_ref=credential_receipt_ref,
            credential_revision=credential_revision,
            direct_dispatch_allowed=allow_direct_dispatch,
        )
        composition = WebRuntimeComposition(
            repository=repository,
            search_backend=search_backend,
            open_backend=open_backend,
            composition_sha256=hashlib.sha256(
                canonical_json_bytes(
                    {
                        "execution_id": self._execution_id,
                        "authority_ref": self._domain_authority.authority_ref,
                        "nonce": secrets.token_hex(32),
                    }
                )
            ).hexdigest(),
            _authority=authority,
        )
        authority.attach(composition)
        return composition

    def create_credential_bound_composition(
        self,
        *,
        credential_store: CredentialStore,
        settings: WorkbenchV2Settings,
        search_service: WebSearchService,
        open_service: WebOpenService,
    ) -> WebRuntimeComposition:
        if (
            type(credential_store) is not CredentialStore
            or type(settings) is not WorkbenchV2Settings
        ):
            raise ToolGatewayDormantError("web credential test root is invalid")
        backend_id = search_service._settings.backend.value
        projection = credential_store.describe_native_search(backend_id)
        configured_key = search_service._settings.api_key
        if configured_key:
            try:
                resolved = credential_store.resolve_for_provider(
                    projection.credential_ref,
                    expected_generation=projection.generation,
                ).get_secret_value()
            except CredentialNotConfigured as error:
                raise ToolGatewayDormantError(
                    "managed web search credential is unavailable"
                ) from error
            if not hmac.compare_digest(configured_key, resolved):
                raise ToolGatewayDormantError(
                    "managed web search service uses a foreign credential"
                )
        return self.create_composition(
            search_service=search_service,
            open_service=open_service,
            credential_revision=projection.generation,
            credential_receipt_ref=projection.credential_ref,
            credential_store=credential_store,
            settings=settings,
            allow_direct_dispatch=False,
        )


__all__ = [
    "GatewayOnlyTestWebToolExecutionBackend",
    "WebRuntimeComposition",
    "WebRuntimeTestFactory",
    "WebToolExecutionBackend",
]
