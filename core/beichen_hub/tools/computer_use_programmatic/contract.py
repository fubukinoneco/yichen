"""Bounded plans for a host-enrolled external headless browser target."""

from __future__ import annotations

import re
import ssl
from dataclasses import dataclass, field
from math import isfinite
from typing import Annotated, Literal

from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_validator


PATH_PATTERN = r"^/(?:[A-Za-z0-9_-]+(?:/[A-Za-z0-9_-]+)*)?$"
MAX_READ_CHARS = 256
MAX_BODY_BYTES = 65_536
MAX_FORM_BYTES = 4_096
MAX_STEPS = 8
MAX_JOB_SECONDS = 30

RoutePath = Annotated[str, StringConstraints(max_length=128, pattern=PATH_PATTERN)]
TestId = Annotated[str, StringConstraints(pattern=r"^[A-Za-z0-9_-]{1,64}$")]


def _endpoint_tls(pem: str) -> ssl.SSLContext:
    der = ssl.PEM_cert_to_DER_cert(pem)

    class PinnedTLSObject(ssl.SSLObject):
        def do_handshake(self) -> None:
            super().do_handshake()
            if self.getpeercert(binary_form=True) != der:
                raise ssl.SSLCertVerificationError("programmatic endpoint certificate mismatch")

    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    tls.minimum_version = ssl.TLSVersion.TLSv1_2
    # httpx's async TLS transport uses wrap_bio. Pin the leaf before any HTTP bytes.
    tls.sslobject_class = PinnedTLSObject
    tls.load_verify_locations(cadata=ssl.DER_cert_to_PEM_cert(der))
    return tls


class _Wire(BaseModel):
    model_config = ConfigDict(extra="forbid", frozen=True, strict=True)


class Navigate(_Wire):
    action: Literal["navigate"]
    path: RoutePath


class Fill(_Wire):
    action: Literal["fill"]
    test_id: TestId
    text: str = Field(max_length=512)


class Read(_Wire):
    action: Literal["read"]
    test_id: TestId


class Submit(_Wire):
    action: Literal["submit"]
    test_id: TestId


class Verify(_Wire):
    path: RoutePath
    test_id: TestId
    equals: str = Field(min_length=1, max_length=MAX_READ_CHARS)


class JobPlan(_Wire):
    steps: Annotated[
        tuple[Navigate | Fill | Read | Submit, ...],
        Field(min_length=1, max_length=MAX_STEPS, strict=False),
    ]
    verify: Verify | None = None
    timeout_seconds: int = Field(default=15, ge=1, le=MAX_JOB_SECONDS)

    @model_validator(mode="after")
    def _shape(self) -> JobPlan:
        if not isinstance(self.steps[0], Navigate):
            raise ValueError("a plan starts with navigate")
        submit_steps = [index for index, step in enumerate(self.steps) if isinstance(step, Submit)]
        if submit_steps:
            if submit_steps != [len(self.steps) - 1] or self.verify is None:
                raise ValueError("one final submit requires an independent readback")
        elif self.verify is not None or any(isinstance(step, Fill) for step in self.steps):
            raise ValueError("fill and effect verification require a submit")
        elif not any(isinstance(step, Read) for step in self.steps):
            raise ValueError("an observation plan requires a read")
        return self


class JobRef(_Wire):
    job_id: Annotated[str, StringConstraints(pattern=r"^[0-9a-f]{32}$")]


@dataclass(frozen=True, slots=True)
class Scope:
    """Runtime-only ownership. No field is accepted in a plan or job query."""

    owner_id: str
    principal_id: str
    workspace_id: str
    source_instance: str
    session_id: str
    run_id: str
    worker_generation: int


@dataclass(frozen=True, slots=True)
class LoopbackTarget:
    """An operator-enrolled dedicated HTTPS target, never selected by the model."""

    target_id: str
    port: int
    endpoint_certificate: str = field(repr=False)
    read_paths: frozenset[str]
    submit_path: str | None = None
    _tls: ssl.SSLContext = field(init=False, repr=False, compare=False)

    def __post_init__(self) -> None:
        if re.fullmatch(r"[A-Za-z0-9_-]{1,64}", self.target_id) is None:
            raise ValueError("invalid programmatic target ID")
        if type(self.port) is not int or not 1 <= self.port <= 65_535:
            raise ValueError("invalid programmatic target port")
        if not isinstance(self.read_paths, frozenset) or not 1 <= len(self.read_paths) <= 16:
            raise ValueError("expected a bounded immutable path allowlist")
        paths = (*self.read_paths, *((self.submit_path,) if self.submit_path is not None else ()))
        if any(len(path) > 128 or re.fullmatch(PATH_PATTERN, path) is None for path in paths):
            raise ValueError("invalid programmatic target path")
        cert = self.endpoint_certificate.strip()
        if len(cert) > 8_192 or cert.count("-----BEGIN CERTIFICATE-----") != 1 or cert.count(
            "-----END CERTIFICATE-----"
        ) != 1:
            raise ValueError("a single dedicated target certificate is required")
        object.__setattr__(self, "_tls", _endpoint_tls(cert))

    @property
    def origin(self) -> str:
        return f"https://127.0.0.1:{self.port}"

    def policy_error(self, plan: JobPlan) -> str | None:
        if any(isinstance(step, Navigate) and step.path not in self.read_paths for step in plan.steps):
            return "path_not_authorized"
        if plan.verify is not None:
            if self.submit_path is None:
                return "submit_not_authorized"
            # The known distinct GET is checked before and after the write.
            if plan.verify.path not in self.read_paths or plan.verify.path == self.submit_path:
                return "readback_path_not_authorized"
        return None


@dataclass(frozen=True, slots=True)
class Grant:
    """A live host approval for the exact scope and target, not a tool-call ID."""

    grant_id: str
    scope: Scope
    target: LoopbackTarget
    expires_at: float

    def __post_init__(self) -> None:
        if re.fullmatch(r"[0-9a-f]{32}", self.grant_id) is None or not isfinite(self.expires_at):
            raise ValueError("invalid programmatic grant")
