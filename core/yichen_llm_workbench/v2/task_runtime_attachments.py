"""Trusted, root-local tool loans; never a public Task payload or global catalog."""
from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
import re
import threading
from types import MappingProxyType

from .budget import BudgetPolicySnapshot
from .contracts import TaskOriginKind, canonical_sha256
from .production_config import ManagedNonWebToolBundle
from .standard_port_contracts import StandardTaskCallerGrant, StandardTaskSubmitRequest
from .standard_task_refs import public_task_ref, task_ref_scope_payload
from .tools.registry import UnifiedToolRegistry


_ATTACHMENT_KIND = "current-task-tool-attachment.v1"
_DIGEST = re.compile(r"[0-9a-f]{64}")
NATIVE_TASK_DRAFT_OPERATION = "llm.workbench.task_draft.v1"


def _scope_sha256(caller, task_port_ref, caller_idempotency_key):
    return canonical_sha256({
        "kind": "current-task-tool-attachment-scope.v1",
        **task_ref_scope_payload(origin=caller.origin, task_port_ref=task_port_ref),
        "caller_idempotency_key": caller_idempotency_key,
        "producer_binding": (caller.producer_binding.model_dump(mode="json")
            if caller.producer_binding is not None else None),
        "remote_provenance": (caller.remote_provenance.model_dump(mode="json")
            if caller.remote_provenance is not None else None),
    })


class _ToolLoan:
    def __init__(self):
        self.owner = None
        self.released = False
        self.releasing = False
        self.lock = threading.RLock()


@dataclass(frozen=True, slots=True)
class TrustedTaskToolAttachment:
    """Host-created immutable declaration plus an exactly-once borrow release.

    The host owns an unadopted object (including an idempotent duplicate). Once
    adopted, only the root's retirement or a proven unadmitted build failure
    releases it. The callback revokes this loan, never deletes caller files.
    It must be safe to retry if it raises before confirming release.
    """

    caller: StandardTaskCallerGrant
    task_port_ref: str
    caller_idempotency_key: str
    declaration_sha256: str
    bundle: ManagedNonWebToolBundle
    release: Callable[[], None] = field(repr=False, compare=False)
    sequence_skill: object | None = field(default=None, repr=False, compare=False)
    monitor_alerts: Callable[[str], str] | None = field(default=None, repr=False, compare=False)
    take_image: Callable | None = field(default=None, repr=False, compare=False)
    record_image_receipt: Callable | None = field(default=None, repr=False, compare=False)
    _loan: _ToolLoan = field(default_factory=_ToolLoan, init=False, repr=False, compare=False)
    metadata: Mapping[str, str] = field(init=False)

    def __post_init__(self):
        if (type(self.caller) is not StandardTaskCallerGrant
                or self.caller.origin.authenticated is not True
                or self.caller.origin.origin_kind not in {
                    TaskOriginKind.WORKBENCH_USER, TaskOriginKind.MODULE, TaskOriginKind.COMPONENT, TaskOriginKind.BEICHEN,
                }
                or self.task_port_ref not in self.caller.allowed_task_port_refs
                or type(self.caller_idempotency_key) is not str
                or not 1 <= len(self.caller_idempotency_key) <= 200
                or not all(33 <= ord(char) <= 126 for char in self.caller_idempotency_key)
                or type(self.declaration_sha256) is not str
                or _DIGEST.fullmatch(self.declaration_sha256) is None
                or type(self.bundle) is not ManagedNonWebToolBundle
                or not self.bundle.descriptors
                or not self.bundle.backends
                or not callable(self.release)):
            raise ValueError("temporary tools require a trusted, materialized host loan")
        if self.caller.origin.origin_kind is TaskOriginKind.BEICHEN and (
            self.caller.origin.owner.owner_namespace != "desktop.beichen"
            or self.caller.remote_provenance is not None or not self.native_task_draft_only
        ):
            raise ValueError("a materialized host loan can bind only Beichen's own delegated Task draft")
        if self.take_image is not None or self.record_image_receipt is not None:
            if (not callable(self.take_image) or not callable(self.record_image_receipt)
                    or self.caller.remote_provenance is not None
                    or (self.caller.origin.origin_kind, self.caller.origin.owner.owner_namespace) not in {
                        (TaskOriginKind.MODULE, "desktop.module"), (TaskOriginKind.COMPONENT, "desktop.component"),
                    }):
                raise ValueError("temporary tool images require an original native owner loan")
        if self.sequence_skill is not None:
            from .sequence_skill_transport import InstalledTaskSkill

            if (type(self.sequence_skill) is not InstalledTaskSkill or self.caller.origin.origin_kind is not TaskOriginKind.MODULE
                    or self.caller.origin.owner.owner_namespace != "desktop.module" or self.caller.remote_provenance is not None):
                raise ValueError("Sequence Task Skill requires the original installed Module loan")
        catalog_sha256 = canonical_sha256({
            "kind": "current-task-tool-attachment-catalog.v1",
            # Admission identity describes the declared tool, not a live health
            # observation. Exact health/descriptor/profile checks still apply
            # to the original frozen bundle at admission and execution.
            "descriptors": [item.model_dump(mode="json", exclude={"descriptor_sha256", "health"})
                for item in self.bundle.descriptors],
            "profiles": [item.model_dump(mode="json", exclude={"profile_sha256", "descriptor_sha256"})
                for item in self.bundle.attempt_reservation_profiles],
        })
        object.__setattr__(self, "metadata", MappingProxyType({
            "kind": _ATTACHMENT_KIND,
            "declaration_sha256": self.declaration_sha256,
            "catalog_sha256": catalog_sha256,
            "scope_sha256": _scope_sha256(self.caller, self.task_port_ref, self.caller_idempotency_key),
        }))

    @property
    def native_task_draft_only(self):
        return all(item.origin.package_host_operation == NATIVE_TASK_DRAFT_OPERATION
                   for item in self.bundle.descriptors)

    @classmethod
    def create(cls, **values):
        return cls(**values)

    def validate_submission(self, caller, request):
        if (type(request) is not StandardTaskSubmitRequest or caller != self.caller
                or request.task_port_ref != self.task_port_ref
                or request.caller_idempotency_key != self.caller_idempotency_key):
            raise ValueError("temporary tool loan differs from its authenticated submission")

    @property
    def adopted(self):
        with self._loan.lock:
            return self._loan.owner is not None

    @property
    def released(self):
        with self._loan.lock:
            return self._loan.released

    def adopted_public_execution_ref(self):
        with self._loan.lock:
            owner = self._loan.owner
        if owner is None:
            return None
        return public_task_ref(origin=self.caller.origin, task_port_ref=self.task_port_ref,
            execution_id=owner[1])

    def _adopt(self, kernel, execution_id):
        with self._loan.lock:
            if self._loan.owner is not None or self._loan.released or self._loan.releasing:
                raise ValueError("temporary tool loan has already been adopted")
            self._loan.owner = (kernel, execution_id)

    def _release(self, kernel, execution_id):
        return self._finish_release((kernel, execution_id))

    def release_unadopted(self):
        """Release only the unused loan, never an idempotent original task."""
        return self._finish_release(None)

    def _finish_release(self, owner):
        with self._loan.lock:
            if self._loan.owner != owner:
                raise ValueError("temporary tool loan belongs to another root")
            if self._loan.released:
                return True
            if self._loan.releasing:
                return False
            self._loan.releasing = True
        try:
            self.release()
        except BaseException:
            with self._loan.lock:
                self._loan.releasing = False
            raise
        with self._loan.lock:
            self._loan.released, self._loan.releasing = True, False
        return True

    def host_execution_binding(self, execution_id):
        """Derive a callback route from the original root/child registry."""
        with self._loan.lock:
            owner = self._loan.owner
            if owner is None or self._loan.released or self._loan.releasing:
                raise ValueError("temporary tool loan is not active")
        kernel, root_execution_id = owner
        session = kernel.coordinator.get(execution_id)
        root = kernel.coordinator.get(root_execution_id)
        if (session is None or root is None
                or session.spec.root_execution_id != root_execution_id):
            raise ValueError("temporary tool execution belongs to another root")
        return self._host_root_binding(root.spec)

    def host_skill_execution(self, execution_id, kind):
        with self._loan.lock:
            owned = self._loan.owner
            if owned is None or self._loan.released or self._loan.releasing or self.sequence_skill is None:
                raise ValueError("Sequence Skill loan is not active")
        kernel, root_id = owned
        root = kernel.coordinator.get(root_id)
        session = kernel.coordinator.get(execution_id)
        if (root is None or session is None or session.spec.root_execution_id != root_id
                or root.spec.caller != self.caller):
            raise ValueError("Sequence Skill execution lost its original Task loan")
        if session is root:
            if kind != "check":
                raise ValueError("Main Task may only inspect exact Skill metadata")
        elif (session.spec.parent_execution_id != root_id or session.parent_attempt is None
              or root.children.get(execution_id) is not session or session.sequence_skill is None
              or session.sequence_skill.execution_id != execution_id or session.sequence_skill.pin != self.sequence_skill.pin):
            raise ValueError("Sequence Skill requires the original admitted child allocation")
        if kind != "terminal" and (not root.owner.snapshot().accepts_successor_work
                or not session.owner.snapshot().accepts_successor_work or session.shutdown_requested):
            raise ValueError("Sequence Skill Task scope is no longer live")
        return self._host_root_binding(root.spec)

    def host_release_binding(self):
        """Called only by the release callback, after the kernel's release proof."""
        with self._loan.lock:
            if not self._loan.releasing:
                raise ValueError("temporary tool loan is not being released")
            owner = self._loan.owner
        if owner is None:
            return {"reason": "unadmitted", "root": None}
        kernel, root_execution_id = owner
        root = kernel.coordinator.get(root_execution_id)
        if root is None:
            return {"reason": "unadmitted", "root": None}
        return {"reason": "retired", "root": self._host_root_binding(root.spec)}

    def reconcile_retirement(self, *, caller, public_execution_ref):
        """Retry only the original kernel's existing retirement release proof."""
        with self._loan.lock:
            if caller != self.caller or self._loan.owner is None:
                raise ValueError("retirement reconciliation requires the original adopted caller")
            kernel, execution_id = self._loan.owner
        if public_execution_ref != public_task_ref(origin=self.caller.origin,
                task_port_ref=self.task_port_ref, execution_id=execution_id):
            raise ValueError("retirement reconciliation belongs to another execution")
        root = kernel.coordinator.get(execution_id)
        if root is None or root.spec.caller != caller:
            raise ValueError("retirement reconciliation lost its original root")
        kernel.release_retired_root_inputs(root)
        return self.released

    def host_cancellation_binding(self, public_execution_ref):
        """Observe the real original root/child cancellation, not a UI intent."""
        with self._loan.lock:
            if self._loan.owner is None or self._loan.released:
                return None
            kernel, root_execution_id = self._loan.owner
        root = kernel.coordinator.get(root_execution_id)
        if root is None or root.spec.caller != self.caller:
            raise ValueError("cancellation lost its original task root")
        target = next((session for session in kernel.coordinator.sessions()
            if session.spec.root_execution_id == root_execution_id
            and public_task_ref(origin=self.caller.origin, task_port_ref=self.task_port_ref,
                execution_id=session.execution_id) == public_execution_ref), None)
        if target is None or target.owner is None or target.owner.snapshot().cancel_ref is None:
            return None
        cancelled = []
        stack = [target]
        while stack:
            session = stack.pop()
            if session.spec.root_execution_id != root_execution_id:
                raise ValueError("cancelled descendant belongs to another root")
            if session.owner is not None and session.owner.snapshot().cancel_ref is not None:
                cancelled.append(session.execution_id)
            stack.extend(tuple(session.children.values()))
        return {"root": self._host_root_binding(root.spec),
            "root_cancelled": target.execution_id == root_execution_id,
            "execution_ids": sorted(cancelled)}

    @staticmethod
    def _host_root_binding(spec):
        return {
            "root_execution_id": spec.root_execution_id,
            "public_execution_ref": public_task_ref(
                origin=spec.caller.origin,
                task_port_ref=spec.request.task_port_ref,
                execution_id=spec.root_execution_id,
            ),
            "external_task_ref": spec.request.external_task_ref,
        }


def task_submission_sha256(request, attachment_metadata=None):
    """The absent-loan branch is byte-for-byte the original request digest."""
    request_sha256 = canonical_sha256(request)
    if attachment_metadata is None:
        return request_sha256
    if (not isinstance(attachment_metadata, Mapping)
            or set(attachment_metadata) != {
                "kind", "declaration_sha256", "catalog_sha256", "scope_sha256",
            }
            or attachment_metadata.get("kind") != _ATTACHMENT_KIND
            or any(type(attachment_metadata[name]) is not str
                or _DIGEST.fullmatch(attachment_metadata[name]) is None
                for name in ("declaration_sha256", "catalog_sha256", "scope_sha256"))):
        raise ValueError("invalid temporary tool admission metadata")
    return canonical_sha256({
        "kind": "current-task-submission-with-tool-attachment.v1",
        "request_sha256": request_sha256,
        "tool_attachment": dict(attachment_metadata),
    })


def validate_historical_attachment(metadata, caller, request):
    task_submission_sha256(request, metadata)
    if metadata["scope_sha256"] != _scope_sha256(
            caller, request.task_port_ref, request.caller_idempotency_key):
        raise ValueError("historical temporary tool scope differs from its admission")


@dataclass(frozen=True, slots=True)
class TaskToolOverlay:
    registry: UnifiedToolRegistry
    budget_policy: BudgetPolicySnapshot
    bundle: ManagedNonWebToolBundle


def build_task_tool_overlay(*, registry, budget_policy, attachment, clock):
    """Borrow common descriptors without changing their sealed registry/policy."""
    return _build_private_tool_overlay(registry=registry, budget_policy=budget_policy, private=attachment.bundle, clock=clock)


def _build_private_tool_overlay(*, registry, budget_policy, private, clock):
    """Construct a frozen view; the calling owner must already authorize the private bundle."""
    common = registry.management_snapshot
    if set(item.descriptor_ref for item in common.descriptors).intersection(
            item.descriptor_ref for item in private.descriptors):
        raise ValueError("temporary tool ref collides with the common catalog")
    view = UnifiedToolRegistry(clock=clock)
    for descriptor in (*common.descriptors, *private.descriptors):
        view.register_management_descriptor(descriptor)
    snapshot = view.seal_management_registry()
    values = {name: getattr(budget_policy, name) for name in (
        "policy_ref", "settings_revision", "admission_task_settings_sha256", "hard_limits",
        "initial_soft_tranche", "maximum_step_attempt_reservation", "maximum_continuation_tranche",
        "closure_tranche", "minimum_marginal_value_bps", "soft_warning_remaining_bps", "fuse_on_unknown_dimensions",
    )}
    policy = BudgetPolicySnapshot.create(**values,
        management_tool_registry_sha256=snapshot.registry_sha256,
        tool_attempt_profiles=budget_policy.tool_attempt_profiles + private.attempt_reservation_profiles)
    return TaskToolOverlay(view, policy, private)
