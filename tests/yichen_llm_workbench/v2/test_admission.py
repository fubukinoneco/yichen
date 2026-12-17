from __future__ import annotations

import json
import os
import subprocess
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path
from threading import Event, Thread

import pytest

import core.yichen_llm_workbench.v2.admission as admission_module
import core.yichen_llm_workbench.v2.runtime_instances as runtime_instances_module
from core.yichen_llm_workbench.v2.store import store as store_module

from core.yichen_llm_workbench.v2.admission import (
    AdmissionAuthenticationError,
    AdmissionConflictError,
    AdmissionController,
    AdmissionRecoveryError,
    AdmissionTaskSettingsSnapshot,
    B04StartupRecoveryCoordinator,
    RetiredAdmissionMarker,
    derive_scoped_external_idempotency_key,
)
from core.yichen_llm_workbench.v2.config import (
    ChildModelSelectionPolicy,
    RoleModelDefaults,
    WorkbenchV2Settings,
)
from core.yichen_llm_workbench.v2.contracts import (
    AcceptanceContract,
    AgentLogicalState,
    OwnerRef,
    TaskLifecycleState,
    TaskOriginEnvelope,
    TaskOriginKind,
    TaskPhase,
    TaskSubmitRequest,
    TerminalDisposition,
    canonical_json_bytes,
    canonical_sha256,
)
from core.yichen_llm_workbench.v2.identity_contracts import (
    AgentNameCategory,
    DisplayLanguage,
    NameLeaseReleaseReason,
    TitleSourcePolicySnapshot,
)
from core.yichen_llm_workbench.v2.name_catalog import (
    ManagedAgentName,
    ManagedNameCatalogAsset,
    NameCatalog,
    NameCatalogSource,
    NamePool,
)
from core.yichen_llm_workbench.v2.scheduler import DurableMainScheduler
from core.yichen_llm_workbench.v2.effect_queue import DurableEffectClaimQueue
from core.yichen_llm_workbench.v2.leases import MainSessionLeaseManager
from core.yichen_llm_workbench.v2.runtime_instances import begin_clean_runtime_instance
from core.yichen_llm_workbench.v2.store import (
    MAIN_AGENT_SNAPSHOT_EVENT,
    TASK_SNAPSHOT_EVENT,
    FinalLedgerStore,
    IdentityAllocator,
    LedgerEvent,
    StartupAuthorityError,
    TaskExecutionStore,
)
from tests.yichen_llm_workbench.v2.phase_gate import PhaseGate


class _Authenticator:
    def authenticate(self, origin: TaskOriginEnvelope) -> TaskOriginEnvelope:
        return origin


class _TitleResolver:
    def resolve_title(
        self,
        request: TaskSubmitRequest,
        origin: TaskOriginEnvelope,
    ) -> TitleSourcePolicySnapshot:
        del origin
        return TitleSourcePolicySnapshot(
            task_port_ref=request.task_port_ref,
            title_source_policy_ref="title-policy:test-port",
            title_policy_version="1",
            canonicalizer_version="test-1",
            title_source_sha256=canonical_sha256({"goal": request.goal}),
            title_excerpt=request.goal[:80],
            placeholder_used=False,
        )


class _StartupDownstream:
    def __init__(self, order: list[str] | None = None) -> None:
        self.order = order

    def _record(self, phase: str) -> None:
        if self.order is not None:
            self.order.append(phase)

    def recover_open_effect_authorizations(
        self, execution_ids: tuple[str, ...]
    ) -> None:
        assert len(set(execution_ids)) == len(execution_ids)
        self._record("open_effect_authorizations")

    def recover_b09_attempts(self, execution_ids: tuple[str, ...]) -> None:
        assert len(set(execution_ids)) == len(execution_ids)
        self._record("b09_attempts")

    def recover_b08_sagas_and_outbox(
        self, execution_ids: tuple[str, ...]
    ) -> None:
        assert len(set(execution_ids)) == len(execution_ids)
        self._record("b08_sagas_and_outbox")


def _startup_downstream(
    coordinator: B04StartupRecoveryCoordinator,
    startup_authority: object,
    order: list[str] | None = None,
):
    del order
    return coordinator._compose_downstream_recovery_port(
        startup_authority=startup_authority,
        effect_queue=DurableEffectClaimQueue(coordinator.task_store.data_root),
        provider_recovery_port=None,
        b09_gateways={},
        b08_controllers={},
    )


def _complete_startup(
    controller: AdmissionController,
    task_store: TaskExecutionStore,
    scheduler: DurableMainScheduler,
    lease_manager: MainSessionLeaseManager,
) -> None:
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(task_store.data_root),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )
    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert result.startup_state == "handoff_complete", result.startup_blockers


def _startup_coordinator_for_store(
    task_store: TaskExecutionStore,
) -> B04StartupRecoveryCoordinator:
    allocator = IdentityAllocator(
        task_store.data_root,
        name_selector=lambda candidates: candidates[0],
    )
    scheduler = DurableMainScheduler(task_store)
    controller = AdmissionController(
        task_store=task_store,
        identity_allocator=allocator,
        name_catalog=_catalog(),
        title_resolver=_TitleResolver(),
        origin_authenticator=_Authenticator(),
        scheduler=scheduler,
        task_settings_provider=_task_settings,
        wall_clock=lambda: datetime(2026, 8, 24, tzinfo=timezone.utc),
        now_ms=lambda: 1_777_000_000_000,
    )
    return B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(task_store.data_root),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )


def _complete_store_startup_handoff(task_store: TaskExecutionStore) -> None:
    """Complete the real B04 pipeline for fixtures without live obligations."""

    coordinator = _startup_coordinator_for_store(task_store)
    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert result.startup_state == "handoff_complete", result.startup_blockers


def _catalog(
    *,
    main_available: bool = True,
    main_name_count: int = 1,
) -> NameCatalog:
    if main_name_count not in (1, 2):
        raise ValueError("test catalog supports one or two MainAgent names")
    source = NameCatalogSource(
        authority_ref="authority.test",
        source_url="https://example.invalid/catalog",
        source_version="test-1",
        scope="B04 deterministic test catalog.",
        reuse_note="Synthetic test data only.",
    )
    if main_available:
        entry = ManagedAgentName(
            name_ref="constellation:andromeda",
            english_name_key="andromeda",
            zh_cn="仙女座",
            en="Andromeda",
            category=AgentNameCategory.CONSTELLATION,
            pool=NamePool.MAIN,
            source_authority_refs=(source.authority_ref,),
            source_version="test-1",
            enabled=True,
            aliases=(),
        )
    else:
        entry = ManagedAgentName(
            name_ref="star:sirius",
            english_name_key="sirius",
            zh_cn="天狼星",
            en="Sirius",
            category=AgentNameCategory.STAR,
            pool=NamePool.CHILD,
            source_authority_refs=(source.authority_ref,),
            source_version="test-1",
            enabled=True,
            aliases=(),
        )
    entries = [entry]
    if main_available and main_name_count == 2:
        entries.append(
            ManagedAgentName(
                name_ref="constellation:orion",
                english_name_key="orion",
                zh_cn="猎户座",
                en="Orion",
                category=AgentNameCategory.CONSTELLATION,
                pool=NamePool.MAIN,
                source_authority_refs=(source.authority_ref,),
                source_version="test-1",
                enabled=True,
                aliases=(),
            )
        )
    return NameCatalog(
        ManagedNameCatalogAsset(
            catalog_version="test-1",
            catalog_revision="test-r1",
            published_at="2026-08-24",
            coverage_scope="B04 deterministic tests only.",
            default_locale=DisplayLanguage.ZH_CN,
            sources=(source,),
            entries=tuple(entries),
        )
    )


def _origin(*, auth_ref: str = "auth-1", caller_ref: str = "caller-1") -> TaskOriginEnvelope:
    owner = OwnerRef(owner_namespace="person/workbench", owner_id="owner-1")
    return TaskOriginEnvelope(
        envelope_kind="trusted_task_origin",
        origin_kind=TaskOriginKind.WORKBENCH_USER,
        owner=owner,
        caller_ref=caller_ref,
        authenticated=True,
        authentication_context_ref=auth_ref,
        beichen_consultation_allowed=False,
    )


def _request(*, goal: str = "Produce a durable result.", key: str = "submit-1") -> TaskSubmitRequest:
    return TaskSubmitRequest(
        schema_version="2.0",
        operation="llm.task.submit",
        caller_idempotency_key=key,
        external_task_ref=None,
        task_port_ref="port:test",
        goal=goal,
        acceptance_contract=AcceptanceContract(
            summary="Return durable evidence.",
            criteria=("Commit the result.",),
            forbidden_outcomes=(),
            output_schema_ref=None,
        ),
        context={},
        task_files=(),
        asset_bindings=(),
        business_input={},
    )


def _task_settings(
    revision: int = 1,
    *,
    main_model_ref: str = "model:test-chat",
    child_model_refs: tuple[str, ...] | None = None,
    selection_policy: ChildModelSelectionPolicy = (
        ChildModelSelectionPolicy.MAIN_AGENT_CHOICE
    ),
    reasoning_option_ref: str = "reasoning.standard",
    compression_target_tokens: int = 256_000,
) -> WorkbenchV2Settings:
    allowed_children = (
        (main_model_ref,) if child_model_refs is None else child_model_refs
    )
    return WorkbenchV2Settings(
        revision=revision,
        default_main_model_ref=main_model_ref,
        role_default_model_refs=RoleModelDefaults(chat=main_model_ref),
        allowed_child_model_refs=allowed_children,
        child_model_selection_policy=selection_policy,
        default_reasoning_option_ref=reasoning_option_ref,
        compression_target_tokens=compression_target_tokens,
    )


def _controller(
    root: Path,
    *,
    catalog: NameCatalog | None = None,
    fault=None,
    task_settings_provider=None,
    task_settings_preflight=None,
    runtime_instance_ref: str | None = None,
) -> tuple[AdmissionController, TaskExecutionStore, IdentityAllocator, DurableMainScheduler]:
    task_store = TaskExecutionStore(root)
    allocator = IdentityAllocator(root, name_selector=lambda candidates: candidates[0])
    scheduler = DurableMainScheduler(task_store)
    controller = AdmissionController(
        task_store=task_store,
        identity_allocator=allocator,
        name_catalog=catalog or _catalog(),
        title_resolver=_TitleResolver(),
        origin_authenticator=_Authenticator(),
        scheduler=scheduler,
        task_settings_provider=task_settings_provider or _task_settings,
        task_settings_preflight=task_settings_preflight,
        wall_clock=lambda: datetime(2026, 8, 24, tzinfo=timezone.utc),
        now_ms=lambda: 1_777_000_000_000,
        fault_injector=fault,
        runtime_instance_ref=runtime_instance_ref,
    )
    return controller, task_store, allocator, scheduler


class _AdmissionCacheEpochOwner:
    pass


class _AdmissionCacheEpochStartupLock:
    @property
    def is_held(self) -> bool:
        return True


class _AdmissionCacheEpochPathAuthority:
    def __init__(self, root: Path) -> None:
        self.root = root.resolve()

    def holds_identity_for(self, path: Path) -> bool:
        candidate = Path(path).resolve()
        return candidate.is_relative_to(self.root) and candidate.is_dir()

    def identity_for(self, path: Path):
        return store_module._PinnedDirectoryAuthority._current_identity(path)

    def _identity_for_key(self, key: str):
        path = Path(key)
        return self.identity_for(path) if self.holds_identity_for(path) else None

    def _held_identity_keys(self) -> set[str]:
        # This cache-only fake admits existing directories, rather than owning handles.
        return {
            os.path.normcase(str(path))
            for path in (self.root, *self.root.rglob("*"))
            if path.is_dir()
        }

    def verify_live_epoch_hold(self) -> None:
        assert self.root.is_dir()

    def _release_live_epoch_hold(self) -> None:
        return None


def _install_admission_cache_epoch(
    monkeypatch: pytest.MonkeyPatch,
    task_store: TaskExecutionStore,
):
    owner = _AdmissionCacheEpochOwner()
    request = store_module._LiveRuntimeEpochRequest(task_store.data_root, owner)
    token = store_module._StartupHandoffToken(
        data_root=task_store.data_root,
        process_id=os.getpid(),
        process_instance_id=store_module._STARTUP_PROCESS_INSTANCE_ID,
        epoch=1,
        nonce="synthetic-admission-cache-epoch",
        ready_record_sha256="0" * 64,
        state_file_identity=store_module._FileIdentity(1, 1, 1),
        startup_lock_identity=store_module._FileIdentity(1, 2, 1),
        authority_directory_identities=(),
    )
    epoch = store_module._LiveRuntimeEpoch(
        request=request,
        token=token,
        path_authority=_AdmissionCacheEpochPathAuthority(task_store.data_root),
        startup_lock=_AdmissionCacheEpochStartupLock(),
    )
    key = store_module._startup_gate_key(task_store.data_root)
    monkeypatch.setitem(store_module._LIVE_RUNTIME_EPOCH_REQUESTS, key, request)
    monkeypatch.setitem(store_module._LIVE_RUNTIME_EPOCHS, key, epoch)
    monkeypatch.setitem(store_module._STARTUP_READY_TOKENS, key, token)
    return epoch, owner


def test_runtime_instance_scopes_new_execution_identity(tmp_path: Path) -> None:
    first, _store, _allocator, _scheduler = _controller(
        tmp_path / "first",
        catalog=_catalog(main_name_count=2),
        runtime_instance_ref="runtime:first-instance",
    )
    first_response = first.submit(_request(), origin=_origin())
    assert first.submit(_request(), origin=_origin()) == first_response

    second, _store, _allocator, _scheduler = _controller(
        tmp_path / "second",
        catalog=_catalog(main_name_count=2),
        runtime_instance_ref="runtime:second-instance",
    )
    second_response = second.submit(_request(), origin=_origin())

    assert first_response.execution_id != second_response.execution_id


def test_clean_runtime_discards_executor_and_preserves_owner_history_and_configuration(
    tmp_path: Path,
) -> None:
    data_root = tmp_path / "data"
    kernel_root = data_root / "v2_kernel"
    controller, _store, _allocator, _scheduler = _controller(
        kernel_root,
        runtime_instance_ref="runtime:old-instance",
    )
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    retained = {
        kernel_root / "final_ledger" / "completed.json": b"legacy-final",
        kernel_root / "final_ledger" / "receipts" / "original" / "terminal_report" / "receipt.json": b"legacy-ack",
        kernel_root / "business-history" / "completed.jsonl": b"original-journal",
        kernel_root / "business-history" / "completed.tool-images.v2.jsonl": b"original-image-fact",
        kernel_root / "current-artifacts" / "original.bin": b"opaque-artifact",
    }
    for path, content in retained.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
    control = data_root / "v2_control" / "settings.json"
    control.parent.mkdir(parents=True)
    control.write_bytes(b"control")
    ocr_policy = data_root / "ocr_state" / "policy.json"
    ocr_policy.parent.mkdir(parents=True)
    ocr_policy.write_bytes(b"ocr-policy")

    result = begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:new-instance",
        now_unix_ms=1_777_000_000_100,
    )

    assert result == ()
    assert TaskExecutionStore(kernel_root).list_live_execution_ids() == ()
    assert {path: path.read_bytes() for path in retained} == retained
    assert control.read_bytes() == b"control"
    assert ocr_policy.read_bytes() == b"ocr-policy"
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def test_clean_runtime_does_not_rotate_twice_for_same_instance(
    tmp_path: Path,
) -> None:
    data_root = tmp_path / "data"
    instance_ref = "runtime:same-instance"
    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref=instance_ref,
        now_unix_ms=1_777_000_000_300,
    )
    sentinel = data_root / "v2_kernel" / "same-instance-sentinel"
    sentinel.write_bytes(b"live")

    assert (
        begin_clean_runtime_instance(
            data_root,
            runtime_instance_ref=instance_ref,
            now_unix_ms=1_777_000_000_400,
        )
        == ()
    )
    assert sentinel.read_bytes() == b"live"
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def test_corrupt_old_live_state_does_not_block_clean_runtime(
    tmp_path: Path,
) -> None:
    data_root = tmp_path / "data"
    corrupt = data_root / "v2_kernel" / "task_state_v2" / "bad-entry"
    corrupt.mkdir(parents=True)
    (corrupt / "task.json").write_bytes(b"{")

    assert (
        begin_clean_runtime_instance(
            data_root,
            runtime_instance_ref="runtime:corrupt-old-state",
            now_unix_ms=1_777_000_000_500,
        )
        == ()
    )
    assert TaskExecutionStore(data_root / "v2_kernel").list_live_execution_ids() == ()
    marker = json.loads(
        (data_root / "v2_runtime_instance.json").read_text(encoding="utf-8")
    )
    assert marker["discard_cleanup_complete"] is True
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def _create_directory_redirect(link: Path, target: Path) -> None:
    try:
        os.symlink(target, link, target_is_directory=True)
        return
    except OSError as symlink_error:
        if os.name != "nt":
            pytest.skip(
                f"directory symlink is unavailable: {type(symlink_error).__name__}"
            )
    result = subprocess.run(
        ["cmd", "/d", "/c", "mklink", "/J", str(link), str(target)],
        check=False,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        pytest.skip("directory junction is unavailable")


@pytest.mark.parametrize(
    "interruption_stage",
    (
        "discard_manifest_committed",
        "old_kernel_isolated",
        "clean_kernel_created",
        "instance_marker_committed",
    ),
)
def test_clean_runtime_restart_finishes_interrupted_discard_transaction(
    tmp_path: Path,
    interruption_stage: str,
) -> None:
    data_root = tmp_path / interruption_stage
    old_state = data_root / "v2_kernel" / "task_state_v2" / "old"
    old_state.mkdir(parents=True)
    (old_state / "task.json").write_bytes(b"old")
    retained = data_root / "v2_kernel" / "business-history" / "completed.jsonl"
    retained.parent.mkdir()
    retained.write_bytes(b"history")
    control = data_root / "v2_control" / "settings.json"
    control.parent.mkdir(parents=True)
    control.write_bytes(b"control")

    def interrupt(stage: str) -> None:
        if stage == interruption_stage:
            raise RuntimeError("injected interruption")

    with pytest.raises(RuntimeError, match="injected interruption"):
        begin_clean_runtime_instance(
            data_root,
            runtime_instance_ref="runtime:interrupted-first",
            now_unix_ms=1_777_000_001_000,
            _fault_injector=interrupt,
        )

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:interrupted-second",
        now_unix_ms=1_777_000_001_001,
    )

    assert TaskExecutionStore(data_root / "v2_kernel").list_live_execution_ids() == ()
    assert not (data_root / "v2_kernel" / "task_state_v2" / "old").exists()
    assert retained.read_bytes() == b"history"
    assert control.read_bytes() == b"control"
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def test_clean_runtime_does_not_follow_redirected_old_kernel(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    data_root.mkdir()
    external = tmp_path / "external"
    external.mkdir()
    sentinel = external / "must-survive"
    sentinel.write_bytes(b"external")
    _create_directory_redirect(data_root / "v2_kernel", external)

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:redirected-kernel",
        now_unix_ms=1_777_000_002_000,
    )

    assert sentinel.read_bytes() == b"external"
    assert (data_root / "v2_kernel").is_dir()
    assert not (data_root / "v2_kernel").is_symlink()


def test_clean_runtime_does_not_treat_redirect_as_retained_owner_leaf(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    kernel = data_root / "v2_kernel"
    kernel.mkdir(parents=True)
    external = tmp_path / "external"
    external.mkdir()
    sentinel = external / "not-workbench-history"
    sentinel.write_bytes(b"external")
    _create_directory_redirect(kernel / "business-history", external)
    begin_clean_runtime_instance(data_root, runtime_instance_ref="runtime:redirected-history")
    assert sentinel.read_bytes() == b"external"
    assert runtime_instances_module._entry_kind(kernel / "business-history") == "missing"


@pytest.mark.skipif(os.name != "nt", reason="Windows owner path case aliases only")
def test_clean_runtime_keeps_windows_case_alias_of_original_history(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    kernel = data_root / "v2_kernel"
    spelling = kernel / "Business-History"
    spelling.mkdir(parents=True)
    (spelling / "original.jsonl").write_bytes(b"old authority")
    begin_clean_runtime_instance(data_root, runtime_instance_ref="runtime:case-history")
    assert (spelling / "original.jsonl").read_bytes() == b"old authority"


def test_older_interrupted_payload_holds_history_without_overwriting_active_owner(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    discard_root = data_root / "v2_discarded_runtime"
    transaction_id = "discard-1777000002000-0123456789ab"
    payload = discard_root / (transaction_id + ".payload")
    prior_history = payload / "business-history" / "original.jsonl"
    prior_history.parent.mkdir(parents=True)
    prior_history.write_bytes(b"previous evidence")
    manifest = discard_root / (transaction_id + ".json")
    manifest.write_text(json.dumps({"schema_version": "workbench-runtime-discard.v1", "transaction_id": transaction_id,
        "payload_name": payload.name, "created_at_unix_ms": 1777000002000}), encoding="utf-8")
    current = data_root / "v2_kernel" / "business-history" / prior_history.name
    current.parent.mkdir(parents=True)
    current.write_bytes(b"active owner evidence")
    old_executor = current.parent.parent / "queue"
    old_executor.write_bytes(b"must not reactivate")

    begin_clean_runtime_instance(data_root, runtime_instance_ref="runtime:review-needed",
        _cleanup_deadline_ms=10_000, _monotonic_clock=lambda: 1.0)

    assert prior_history.read_bytes() == b"previous evidence"
    assert current.read_bytes() == b"active owner evidence"
    assert not old_executor.exists()
    assert set(discard_root.iterdir()) == {manifest, payload}
    marker = json.loads((data_root / "v2_runtime_instance.json").read_text(encoding="utf-8"))
    assert marker["discard_cleanup_error_kind"] == "RetainedHistoryReviewRequired"
    assert marker["observed_discard_cleanup_gap_count"] == 1


def test_clean_runtime_does_not_follow_redirected_discard_root(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    old_state = data_root / "v2_kernel" / "old"
    old_state.mkdir(parents=True)
    (old_state / "task.json").write_bytes(b"old")
    external = tmp_path / "external-discard"
    external.mkdir()
    sentinel = external / "must-survive"
    sentinel.write_bytes(b"external")
    _create_directory_redirect(data_root / "v2_discarded_runtime", external)

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:redirected-discard",
        now_unix_ms=1_777_000_002_100,
    )

    assert sentinel.read_bytes() == b"external"
    assert TaskExecutionStore(data_root / "v2_kernel").list_live_execution_ids() == ()
    safe_roots = tuple(data_root.glob("v2_discarded_runtime-safe-*"))
    assert len(safe_roots) == 1
    assert tuple(safe_roots[0].iterdir()) == ()


def test_clean_runtime_cleanup_failure_does_not_block_new_kernel(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    data_root = tmp_path / "data"
    old_state = data_root / "v2_kernel" / "old"
    old_state.mkdir(parents=True)
    (old_state / "task.json").write_bytes(b"old")
    original_remove = runtime_instances_module._safe_remove_entry
    fail_once = True

    def fail_first_payload(
        path: Path,
        *,
        budget: runtime_instances_module._CleanupBudget,
    ) -> bool:
        nonlocal fail_once
        if fail_once and path.name.endswith(".payload"):
            fail_once = False
            raise PermissionError("injected cleanup denial")
        return original_remove(path, budget=budget)

    monkeypatch.setattr(runtime_instances_module, "_safe_remove_entry", fail_first_payload)
    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:cleanup-failure",
        now_unix_ms=1_777_000_003_000,
    )

    marker = json.loads(
        (data_root / "v2_runtime_instance.json").read_text(encoding="utf-8")
    )
    assert marker["discard_cleanup_complete"] is False
    assert TaskExecutionStore(data_root / "v2_kernel").list_live_execution_ids() == ()

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:cleanup-failure",
        now_unix_ms=1_777_000_003_001,
    )
    marker = json.loads(
        (data_root / "v2_runtime_instance.json").read_text(encoding="utf-8")
    )
    assert marker["discard_cleanup_complete"] is True
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def test_clean_runtime_defers_large_cleanup_at_entry_budget(tmp_path: Path) -> None:
    data_root = tmp_path / "data"
    old_state = data_root / "v2_kernel" / "old"
    old_state.mkdir(parents=True)
    for ordinal in range(8):
        (old_state / f"task-{ordinal}.json").write_bytes(b"old")

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:bounded-cleanup",
        now_unix_ms=1_777_000_004_000,
        _cleanup_entry_budget=3,
        _cleanup_deadline_ms=10_000,
        _monotonic_clock=lambda: 1.0,
    )

    marker = json.loads(
        (data_root / "v2_runtime_instance.json").read_text(encoding="utf-8")
    )
    assert marker["discard_cleanup_complete"] is False
    assert marker["discard_cleanup_error_kind"] == "CleanupBudgetExceeded"
    assert marker["observed_discard_cleanup_gap_count"] >= 1
    assert TaskExecutionStore(data_root / "v2_kernel").list_live_execution_ids() == ()
    assert tuple((data_root / "v2_discarded_runtime").glob("*.payload"))

    begin_clean_runtime_instance(
        data_root,
        runtime_instance_ref="runtime:bounded-cleanup",
        now_unix_ms=1_777_000_004_001,
        _cleanup_entry_budget=100,
        _cleanup_deadline_ms=10_000,
        _monotonic_clock=lambda: 1.0,
    )
    assert tuple((data_root / "v2_discarded_runtime").iterdir()) == ()


def test_task_settings_preflight_rejects_new_intent_before_any_durable_mutation(
    tmp_path: Path,
) -> None:
    preflight_calls: list[int] = []

    def reject(settings: WorkbenchV2Settings) -> None:
        preflight_calls.append(settings.revision)
        raise AdmissionConflictError("sealed Task settings rejected")

    controller, task_store, allocator, scheduler = _controller(
        tmp_path,
        task_settings_preflight=reject,
    )

    def file_snapshot(root: Path) -> tuple[tuple[str, bytes], ...]:
        return tuple(
            (path.relative_to(root).as_posix(), path.read_bytes())
            for path in sorted(root.rglob("*"))
            if path.is_file()
        )

    durable_roots = (
        controller._intent_root,
        allocator.root,
        scheduler._root,
        task_store.task_root,
    )
    before = tuple(file_snapshot(root) for root in durable_roots)

    with pytest.raises(AdmissionConflictError, match="sealed Task settings"):
        controller.submit(_request(), origin=_origin())

    assert preflight_calls == [1]
    assert tuple(file_snapshot(root) for root in durable_roots) == before
    assert not tuple(controller._intent_root.glob("*.json"))
    assert scheduler.snapshot().queued_execution_ids == ()
    assert not allocator._partition_path("person/workbench").exists()
    assert task_store.list_live_execution_ids() == ()


def test_replaying_frozen_admission_intent_skips_current_settings_preflight(
    tmp_path: Path,
) -> None:
    first, _task_store, _allocator, _scheduler = _controller(tmp_path)
    request = _request(key="frozen-settings-replay")
    admitted = first.submit(request, origin=_origin())
    assert admitted.admitted and admitted.execution_id is not None

    def reject_reinterpretation(_settings: WorkbenchV2Settings) -> None:
        raise AssertionError("replay must not run current settings preflight")

    restarted, *_ = _controller(
        tmp_path,
        task_settings_preflight=reject_reinterpretation,
    )
    replay = restarted.submit(
        request,
        origin=_origin(auth_ref="rotated-authentication-context"),
    )

    assert replay == admitted


def test_retired_admission_marker_removes_request_but_preserves_exact_replay(
    tmp_path: Path,
) -> None:
    from core.yichen_llm_workbench.v2.contracts import FinalLedgerRecord
    from tests.yichen_llm_workbench.v2.test_final_records import _final_record

    controller, _task_store, _allocator, _scheduler = _controller(tmp_path)
    request = _request(
        goal="Business payload that must not remain after retention.",
        key="retired-replay",
    )
    admitted = controller.submit(request, origin=_origin())
    assert admitted.execution_id is not None
    assert admitted.main_agent_identity is not None
    assert admitted.main_name_snapshot is not None
    assert admitted.title_snapshot is not None
    base = _final_record(
        admitted.execution_id,
        identity=admitted.main_agent_identity,
        name_snapshot=admitted.main_name_snapshot,
        caller_ref="caller-1",
    )
    wire = base.model_dump(mode="python")
    wire["task_port_ref"] = admitted.task_port_ref
    wire["main_agent"]["task_port_ref"] = admitted.task_port_ref
    wire["main_agent"]["title_snapshot"] = admitted.title_snapshot
    record = FinalLedgerRecord.model_validate(wire)

    assert controller.compact_retired_execution(
        record,
        retired_at_unix_ms=record.finalized_at_unix_ms + 1,
    )
    scoped_key = derive_scoped_external_idempotency_key(
        agent_authority_namespace="person/workbench",
        origin=_origin(),
        request=request,
    )
    raw = json.loads(controller._intent_path(scoped_key).read_text(encoding="utf-8"))
    assert (
        RetiredAdmissionMarker.model_validate_json(json.dumps(raw)).execution_id
        == admitted.execution_id
    )
    assert "request" not in raw
    assert "trusted_origin" not in raw
    assert "task_settings_snapshot" not in raw
    assert "acceptance_contract" not in json.dumps(raw, ensure_ascii=False)
    assert controller.read_admission_snapshot(admitted.execution_id) is None
    assert controller.submit(request, origin=_origin()) == admitted
    with pytest.raises(AdmissionConflictError, match="already bound"):
        controller.submit(
            _request(goal="A different request.", key="retired-replay"),
            origin=_origin(),
        )
    assert not controller.compact_retired_execution(
        record,
        retired_at_unix_ms=record.finalized_at_unix_ms + 2,
    )


def _commit_terminal_task(
    task_store: TaskExecutionStore,
    execution_id: str,
    *,
    event_prefix: str,
) -> None:
    projection, _inbox = task_store.canonical_projections(execution_id)
    task = projection.task_execution
    main = projection.main_agent
    assert task is not None and main is not None
    head = task_store.load_head(execution_id)
    updated_at = task.updated_at_unix_ms + 1
    terminal_task = task.model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.TERMINAL,
            "terminal_disposition": TerminalDisposition.CANCELLED,
            "phase": TaskPhase.RECONCILING,
            "ledger_sequence": head.sequence + 1,
            "final_ledger_record_id": f"{event_prefix}-final",
            "updated_at_unix_ms": updated_at,
        }
    )
    terminal_main = main.model_copy(
        update={
            "state": AgentLogicalState.FINALIZING,
            "updated_at_unix_ms": updated_at,
        }
    )
    owner = main.identity.as_ref()
    task_store.commit(
        execution_id,
        (
            LedgerEvent.create(
                event_id=f"{event_prefix}-task",
                event_type=TASK_SNAPSHOT_EVENT,
                payload=terminal_task.model_dump(mode="json"),
                task_execution_id=execution_id,
                agent_owner=owner,
                occurred_at_unix_ms=updated_at,
            ),
            LedgerEvent.create(
                event_id=f"{event_prefix}-main",
                event_type=MAIN_AGENT_SNAPSHOT_EVENT,
                payload=terminal_main.model_dump(mode="json"),
                task_execution_id=execution_id,
                agent_owner=owner,
                occurred_at_unix_ms=updated_at,
            ),
        ),
        expected_sequence=head.sequence,
        expected_generation=head.generation,
        idempotency_key=event_prefix,
        committed_at_unix_ms=updated_at,
    )


def test_scope_is_exact_and_excludes_rotating_authentication_context() -> None:
    request = _request()
    first = derive_scoped_external_idempotency_key(
        agent_authority_namespace="person/workbench",
        origin=_origin(auth_ref="auth-1"),
        request=request,
    )
    rotated = derive_scoped_external_idempotency_key(
        agent_authority_namespace="person/workbench",
        origin=_origin(auth_ref="auth-2"),
        request=request,
    )
    other_caller = derive_scoped_external_idempotency_key(
        agent_authority_namespace="person/workbench",
        origin=_origin(auth_ref="auth-2", caller_ref="caller-2"),
        request=request,
    )
    assert first == rotated
    assert first != other_caller
    assert len(first) == 64 and first == first.lower()


def test_foreign_authority_fails_before_any_durable_side_effect(tmp_path: Path) -> None:
    controller, task_store, allocator, scheduler = _controller(tmp_path)
    request = _request()
    scoped = derive_scoped_external_idempotency_key(
        agent_authority_namespace="person/workbench",
        origin=_origin(),
        request=request,
    )
    expected_task_root = task_store.task_path(f"task-{scoped[:48]}")
    foreign_partition = allocator._partition_path("foreign/authority")

    def file_snapshot(root: Path) -> tuple[tuple[str, bytes], ...]:
        if not root.exists():
            return ()
        return tuple(
            (path.relative_to(root).as_posix(), path.read_bytes())
            for path in sorted(root.rglob("*"))
            if path.is_file()
        )

    durable_roots = (
        controller._intent_root,
        scheduler._root,
        foreign_partition,
        expected_task_root,
    )
    before = tuple(file_snapshot(root) for root in durable_roots)
    with pytest.raises(AdmissionAuthenticationError):
        controller.submit(
            request,
            origin=_origin(),
            agent_authority_namespace="foreign/authority",
        )

    assert tuple(file_snapshot(root) for root in durable_roots) == before


@pytest.mark.parametrize(
    "stage",
    [
        "after_intent_commit",
        "after_reservation",
        "after_task_publication",
        "after_allocator_publication",
        "after_admitted_intent_commit",
    ],
)
def test_each_admission_crash_point_recovers_one_canonical_mapping(
    tmp_path: Path,
    stage: str,
) -> None:
    raised = False

    def fault(current: str, execution_id: str) -> None:
        nonlocal raised
        del execution_id
        if current == stage and not raised:
            raised = True
            raise RuntimeError("simulated crash")

    controller, _task_store, _allocator, _scheduler = _controller(tmp_path, fault=fault)
    with pytest.raises(RuntimeError, match="simulated crash"):
        controller.submit(_request(), origin=_origin())

    recovered, task_store, allocator, scheduler = _controller(tmp_path)
    responses = recovered.recover_pending()
    assert len(responses) == 1
    response = responses[0]
    assert response.admitted and response.execution_id is not None
    assert task_store.load_head(response.execution_id).sequence == 1
    reservation = allocator.main_reservation_for_task(
        namespace="person/workbench",
        task_execution_id=response.execution_id,
    )
    assert reservation is not None and reservation.published_to_task_ledger
    assert scheduler.snapshot().queued_execution_ids == (response.execution_id,)


def test_next_task_settings_freeze_before_intent_and_survive_recovery(
    tmp_path: Path,
) -> None:
    settings = {
        "current": _task_settings(
            revision=7,
            main_model_ref="model:qwen-local-a",
            child_model_refs=("model:qwen-local-a", "model:qwen-local-b"),
            reasoning_option_ref="reasoning.standard",
            compression_target_tokens=256_000,
        )
    }
    settings_reads = 0
    crashed = False

    def read_current_settings() -> WorkbenchV2Settings:
        nonlocal settings_reads
        settings_reads += 1
        return settings["current"]

    def fault(stage: str, execution_id: str) -> None:
        nonlocal crashed
        del execution_id
        if stage == "after_intent_commit" and not crashed:
            crashed = True
            raise RuntimeError("simulated crash after frozen admission intent")

    first_request = _request(key="settings-task-1")
    controller, *_ = _controller(
        tmp_path,
        catalog=_catalog(main_name_count=2),
        fault=fault,
        task_settings_provider=read_current_settings,
    )
    with pytest.raises(RuntimeError, match="frozen admission intent"):
        controller.submit(first_request, origin=_origin())
    assert settings_reads == 1

    settings["current"] = _task_settings(
        revision=8,
        main_model_ref="model:qwen-local-b",
        child_model_refs=("model:qwen-local-b",),
        selection_policy=ChildModelSelectionPolicy.CONTROLLER_PREFERRED_ORDER,
        reasoning_option_ref="reasoning.deep",
        compression_target_tokens=128_000,
    )
    recovered, task_store, _allocator, _scheduler = _controller(
        tmp_path,
        catalog=_catalog(main_name_count=2),
        task_settings_provider=read_current_settings,
    )
    responses = recovered.recover_pending()
    assert settings_reads == 1
    assert len(responses) == 1
    first_execution_id = responses[0].execution_id
    assert first_execution_id is not None
    first_snapshot = recovered.read_admission_snapshot(first_execution_id)
    assert first_snapshot is not None
    assert first_snapshot.task_settings_snapshot.settings_revision == 7
    assert first_snapshot.task_settings_snapshot.default_main_model_ref == (
        "model:qwen-local-a"
    )
    assert first_snapshot.task_settings_snapshot.role_default_model_refs == (
        RoleModelDefaults(chat="model:qwen-local-a")
    )
    assert first_snapshot.task_settings_snapshot.allowed_child_model_refs == (
        "model:qwen-local-a",
        "model:qwen-local-b",
    )
    assert first_snapshot.task_settings_snapshot.child_model_selection_policy is (
        ChildModelSelectionPolicy.MAIN_AGENT_CHOICE
    )
    assert first_snapshot.task_settings_snapshot.default_reasoning_option_ref == (
        "reasoning.standard"
    )
    assert first_snapshot.task_settings_snapshot.compression_target_tokens == 256_000
    first_projection, _inbox = task_store.canonical_projections(first_execution_id)
    assert first_projection.task_execution is not None
    assert (
        first_projection.task_execution.admission_task_settings_sha256
        == first_snapshot.task_settings_snapshot.snapshot_sha256
    )

    replay = recovered.submit(first_request, origin=_origin(auth_ref="auth-rotated"))
    assert replay.execution_id == first_execution_id
    assert settings_reads == 1
    second = recovered.submit(
        _request(key="settings-task-2"),
        origin=_origin(),
    )
    assert settings_reads == 2
    assert second.execution_id is not None
    second_snapshot = recovered.read_admission_snapshot(second.execution_id)
    assert second_snapshot is not None
    assert second_snapshot.task_settings_snapshot.settings_revision == 8
    assert second_snapshot.task_settings_snapshot.default_main_model_ref == (
        "model:qwen-local-b"
    )
    assert second_snapshot.task_settings_snapshot.child_model_selection_policy is (
        ChildModelSelectionPolicy.CONTROLLER_PREFERRED_ORDER
    )
    assert second_snapshot.task_settings_snapshot.default_reasoning_option_ref == (
        "reasoning.deep"
    )
    assert second_snapshot.task_settings_snapshot.compression_target_tokens == 128_000


def test_admission_settings_snapshot_is_strict_and_missing_durable_fact_fails_closed(
    tmp_path: Path,
) -> None:
    snapshot = AdmissionTaskSettingsSnapshot.from_settings(
        _task_settings(child_model_refs=())
    )
    assert snapshot.allowed_child_model_refs == ()

    invalid_child = snapshot.model_dump(mode="json")
    invalid_child["allowed_child_model_refs"] = ["invalid model ref"]
    invalid_child["snapshot_sha256"] = canonical_sha256(
        {
            key: value
            for key, value in invalid_child.items()
            if key != "snapshot_sha256"
        }
    )
    with pytest.raises(ValueError, match="Child model ref is invalid"):
        AdmissionTaskSettingsSnapshot.model_validate_json(
            canonical_json_bytes(invalid_child)
        )

    changed_revision = snapshot.model_dump(mode="json")
    changed_revision["settings_revision"] += 1
    with pytest.raises(ValueError, match="settings digest does not match"):
        AdmissionTaskSettingsSnapshot.model_validate_json(
            canonical_json_bytes(changed_revision)
        )

    missing_allowed_children = snapshot.model_dump(mode="json")
    del missing_allowed_children["allowed_child_model_refs"]
    with pytest.raises(ValueError):
        AdmissionTaskSettingsSnapshot.model_validate_json(
            canonical_json_bytes(missing_allowed_children)
        )

    def fault(stage: str, _execution_id: str) -> None:
        if stage == "after_intent_commit":
            raise RuntimeError("simulated crash after intent")

    controller, *_ = _controller(tmp_path / "missing", fault=fault)
    with pytest.raises(RuntimeError, match="simulated crash after intent"):
        controller.submit(_request(), origin=_origin())
    intent_paths = tuple(controller._intent_root.glob("*.json"))
    assert len(intent_paths) == 1
    intent_payload = json.loads(intent_paths[0].read_text(encoding="utf-8"))
    del intent_payload["task_settings_snapshot"]
    intent_paths[0].write_text(json.dumps(intent_payload), encoding="utf-8")

    restarted, *_ = _controller(tmp_path / "missing")
    with pytest.raises(
        AdmissionRecoveryError,
        match="durable admission record is invalid",
    ):
        restarted.recover_pending()


def test_same_payload_joins_and_concurrent_different_payload_has_one_winner(
    tmp_path: Path,
) -> None:
    request = _request()

    def submit_same() -> str:
        controller, *_ = _controller(tmp_path)
        response = controller.submit(
            request,
            origin=_origin(auth_ref=f"auth-{id(controller)}"),
        )
        assert response.execution_id is not None
        return response.execution_id

    with ThreadPoolExecutor(max_workers=2) as pool:
        same = tuple(pool.map(lambda _: submit_same(), range(2)))
    assert same[0] == same[1]

    other_root = tmp_path / "different"

    def submit_goal(goal: str):
        controller, *_ = _controller(other_root)
        try:
            return controller.submit(_request(goal=goal), origin=_origin())
        except AdmissionConflictError:
            return None

    with ThreadPoolExecutor(max_workers=2) as pool:
        outcomes = tuple(pool.map(submit_goal, ("Payload A.", "Payload B.")))
    winners = tuple(item for item in outcomes if item is not None)
    assert len(winners) == 1 and winners[0].admitted


def test_pool_exhaustion_does_not_bind_and_concurrent_retry_admits_once(
    tmp_path: Path,
) -> None:
    exhausted, task_store, allocator, scheduler = _controller(
        tmp_path, catalog=_catalog(main_available=False)
    )
    request = _request()
    response = exhausted.submit(request, origin=_origin())
    assert not response.admitted
    assert not response.idempotency_key_bound
    assert response.retryable
    assert allocator.load_projection("person/workbench").reservations == ()
    assert scheduler.snapshot().revision == 2
    assert scheduler.snapshot().queued_execution_ids == ()
    scoped = derive_scoped_external_idempotency_key(
        agent_authority_namespace="person/workbench",
        origin=_origin(),
        request=request,
    )
    assert not task_store.has_live_task(f"task-{scoped[:48]}")

    def retry() -> str:
        controller, *_ = _controller(tmp_path, catalog=_catalog(main_available=True))
        result = controller.submit(request, origin=_origin())
        assert result.execution_id is not None
        return result.execution_id

    with ThreadPoolExecutor(max_workers=2) as pool:
        execution_ids = tuple(pool.map(lambda _: retry(), range(2)))
    assert execution_ids[0] == execution_ids[1]
    assert task_store.load_head(execution_ids[0]).sequence == 1
    projection = allocator.load_projection("person/workbench")
    assert len(projection.reservations) == 1


def test_task_port_resolver_snapshot_is_frozen_on_replay(tmp_path: Path) -> None:
    controller, *_ = _controller(tmp_path)
    first = controller.submit(_request(), origin=_origin(auth_ref="auth-1"))
    second = controller.submit(_request(), origin=_origin(auth_ref="auth-2"))
    assert first == second
    assert first.title_snapshot is not None
    assert first.title_snapshot.title_source_policy_ref == "title-policy:test-port"
    assert first.execution_id is not None
    snapshot = controller.read_admission_snapshot(first.execution_id)
    assert snapshot is not None
    assert snapshot.request == _request()
    assert snapshot.request_sha256 == canonical_sha256(_request())
    assert snapshot.title_snapshot == first.title_snapshot
    assert controller.read_admission_snapshot("task-unknown") is None


def test_read_admission_snapshot_reuses_scoped_projection_and_settings_binding(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, _scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    projection, _inbox = task_store.canonical_projections(response.execution_id)
    assert projection.task_execution is not None
    expected_settings_digest = (
        projection.task_execution.admission_task_settings_sha256
    )

    import core.yichen_llm_workbench.v2.store.projections as projections

    projection_folds = 0
    original_fold_state = projections._build_task_projection_fold_state

    def counted_fold_state(*args, **kwargs):
        nonlocal projection_folds
        projection_folds += 1
        return original_fold_state(*args, **kwargs)

    def unexpected_canonical(*_args, **_kwargs):
        pytest.fail("scoped admission reads must not replay canonical projections")

    monkeypatch.setattr(
        projections,
        "_build_task_projection_fold_state",
        counted_fold_state,
    )
    monkeypatch.setattr(task_store, "canonical_projections", unexpected_canonical)

    with task_store.read_scope(response.execution_id):
        first = controller.read_admission_snapshot(response.execution_id)
        second = controller.read_admission_snapshot(response.execution_id)

    assert first is not None
    assert second == first
    assert first.task_settings_snapshot.snapshot_sha256 == expected_settings_digest
    assert projection_folds == 1


def test_live_admission_snapshot_is_cached_once_per_controller(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    first_controller, task_store, _allocator, _scheduler = _controller(tmp_path)
    response = first_controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    second_controller, _second_store, _allocator, _scheduler = _controller(tmp_path)
    _epoch, _owner = _install_admission_cache_epoch(monkeypatch, task_store)

    reads = {id(first_controller): 0, id(second_controller): 0}
    for controller in (first_controller, second_controller):
        original = controller._read_cold_admission_snapshot

        def counted(execution_id, *, _controller=controller, _original=original):
            reads[id(_controller)] += 1
            return _original(execution_id)

        monkeypatch.setattr(controller, "_read_cold_admission_snapshot", counted)

    first = first_controller.read_admission_snapshot(response.execution_id)
    repeated = first_controller.read_admission_snapshot(response.execution_id)
    other_controller = second_controller.read_admission_snapshot(response.execution_id)

    assert first is not None
    assert repeated is first
    assert other_controller == first
    assert other_controller is not first
    assert reads[id(first_controller)] == 1
    assert reads[id(second_controller)] == 1


def test_missing_live_admission_snapshot_is_not_negative_cached(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, _scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    _epoch, _owner = _install_admission_cache_epoch(monkeypatch, task_store)
    intent_paths = tuple(controller._intent_root.glob("*.json"))
    assert len(intent_paths) == 1
    intent_path = intent_paths[0]
    durable_intent = intent_path.read_bytes()

    intent_path.unlink()
    assert controller.read_admission_snapshot(response.execution_id) is None
    intent_path.write_bytes(durable_intent)

    snapshot = controller.read_admission_snapshot(response.execution_id)
    assert snapshot is not None
    assert snapshot.execution_id == response.execution_id


def test_cleared_live_admission_snapshot_cold_reads_and_rejects_bad_durable_settings(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, _scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    epoch, _owner = _install_admission_cache_epoch(monkeypatch, task_store)
    assert controller.read_admission_snapshot(response.execution_id) is not None

    intent_path = next(
        path
        for path in controller._intent_root.glob("*.json")
        if json.loads(path.read_text(encoding="utf-8"))["execution_id"]
        == response.execution_id
    )
    intent_payload = json.loads(intent_path.read_text(encoding="utf-8"))
    intent_payload["task_settings_snapshot"] = (
        AdmissionTaskSettingsSnapshot.from_settings(
            _task_settings(revision=2, main_model_ref="model:test-chat-b")
        ).model_dump(mode="json")
    )
    intent_path.write_bytes(canonical_json_bytes(intent_payload))
    epoch.invalidate_task_namespace(
        response.execution_id,
        "admission.accepted-snapshot.v1",
    )

    with pytest.raises(
        AdmissionRecoveryError,
        match="admission settings differ from the canonical Task",
    ):
        controller.read_admission_snapshot(response.execution_id)


def test_read_admission_snapshot_without_scope_uses_canonical_during_startup_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )
    canonical_calls = 0
    original_canonical = task_store.canonical_projections

    def counted_canonical(execution_id: str):
        nonlocal canonical_calls
        canonical_calls += 1
        return original_canonical(execution_id)

    monkeypatch.setattr(task_store, "canonical_projections", counted_canonical)

    with coordinator.startup_authority():
        snapshot = controller.read_admission_snapshot(response.execution_id)

    assert snapshot is not None
    assert snapshot.execution_id == response.execution_id
    assert canonical_calls == 1


def test_read_admission_snapshot_rejects_settings_binding_mismatch(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, _scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    intent_paths = tuple(controller._intent_root.glob("*.json"))
    assert len(intent_paths) == 1
    intent_payload = json.loads(intent_paths[0].read_text(encoding="utf-8"))
    intent_payload["task_settings_snapshot"] = (
        AdmissionTaskSettingsSnapshot.from_settings(
            _task_settings(revision=2, main_model_ref="model:test-chat-b")
        ).model_dump(mode="json")
    )
    intent_paths[0].write_bytes(canonical_json_bytes(intent_payload))

    with pytest.raises(
        AdmissionRecoveryError,
        match="admission settings differ from the canonical Task",
    ):
        controller.read_admission_snapshot(response.execution_id)


def test_recovering_successful_intent_does_not_requeue_active_task(tmp_path: Path) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    leases = MainSessionLeaseManager(
        task_store, wall_clock=lambda: 1_777_000_000_100
    )
    _complete_startup(controller, task_store, scheduler, leases)
    assert scheduler.dispatch_next(
        leases,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=1_777_000_000_100,
    ) is not None

    restarted, _store, _allocator2, restarted_scheduler = _controller(tmp_path)
    assert restarted.recover_pending() == (response,)
    snapshot = restarted_scheduler.snapshot()
    assert snapshot.queued_execution_ids == ()
    assert snapshot.active_execution_ids == (response.execution_id,)


def test_recovering_successful_intent_skips_cleaned_live_authority(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, _task_store, _allocator, _scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None

    restarted, restarted_store, _allocator2, restarted_scheduler = _controller(
        tmp_path
    )
    enqueue_calls: list[str] = []
    monkeypatch.setattr(
        restarted_store,
        "has_live_task",
        lambda execution_id: execution_id != response.execution_id,
    )
    monkeypatch.setattr(
        FinalLedgerStore,
        "load_record",
        lambda _store, execution_id: (
            object() if execution_id == response.execution_id else None
        ),
    )
    monkeypatch.setattr(
        restarted_scheduler,
        "enqueue_admitted",
        lambda execution_id, **_kwargs: enqueue_calls.append(execution_id),
    )
    assert restarted.recover_pending() == (response,)
    assert enqueue_calls == []
    intent_path = (
        tmp_path
        / "b04"
        / "admission"
        / "intents"
        / f"{derive_scoped_external_idempotency_key(agent_authority_namespace='person/workbench', origin=_origin(), request=_request())}.json"
    )
    assert intent_path.exists()


def test_startup_recovery_orders_final_authority_before_mutable_b04(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    lease_manager = MainSessionLeaseManager(
        task_store, wall_clock=lambda: 1_777_000_000_100
    )
    _complete_startup(controller, task_store, scheduler, lease_manager)
    assert scheduler.dispatch_next(
        lease_manager,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=1_777_000_000_100,
    ) is not None
    final_store = FinalLedgerStore(tmp_path)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=final_store,
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )
    order: list[str] = []
    original_finalizations = final_store._recover_finalizations_for_startup
    original_inventory = task_store.list_live_execution_ids
    original_task_recovery = task_store._recover_task_for_startup
    original_admission_recovery = controller._recover_pending_with_publications
    original_scheduler_recovery = scheduler._recover_for_startup
    original_lease_recovery = lease_manager.recover

    def recover_finalizations(
        *,
        task_store: TaskExecutionStore,
        source_head_sha256: str,
    ):
        order.append("finalizations")
        return original_finalizations(
            task_store=task_store,
            source_head_sha256=source_head_sha256,
        )

    def list_live_execution_ids():
        order.append("inventory")
        return original_inventory()

    def recover_task(execution_id: str, *, source_head_sha256: str):
        order.append("mutable_task")
        return original_task_recovery(
            execution_id,
            source_head_sha256=source_head_sha256,
        )

    def recover_admission(*, startup_source_head_sha256: str | None = None):
        order.append("admission")
        return original_admission_recovery(
            startup_source_head_sha256=startup_source_head_sha256
        )

    def recover_scheduler(*, source_head_sha256: str, retire_execution_ids=()):
        order.append("scheduler")
        return original_scheduler_recovery(
            source_head_sha256=source_head_sha256,
            retire_execution_ids=retire_execution_ids,
        )

    def recover_leases(
        execution_ids: tuple[str, ...],
        *,
        _startup_source_heads=None,
    ):
        order.append("leases")
        return original_lease_recovery(
            execution_ids,
            _startup_source_heads=_startup_source_heads,
        )

    monkeypatch.setattr(
        final_store,
        "_recover_finalizations_for_startup",
        recover_finalizations,
    )
    monkeypatch.setattr(task_store, "list_live_execution_ids", list_live_execution_ids)
    monkeypatch.setattr(task_store, "_recover_task_for_startup", recover_task)
    monkeypatch.setattr(
        controller,
        "_recover_pending_with_publications",
        recover_admission,
    )
    monkeypatch.setattr(
        scheduler,
        "_recover_for_startup",
        recover_scheduler,
    )
    monkeypatch.setattr(lease_manager, "recover", recover_leases)

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(
                coordinator, startup_authority, order
            ),
        )
    assert result.retention_record_ids == ()
    assert result.live_inventory_execution_ids == (response.execution_id,)
    assert result.mutable_task_execution_ids == (response.execution_id,)
    assert result.startup_state == "handoff_complete"
    assert len(result.leases) == 1
    assert [item for item in order if item != "inventory"] == [
        "finalizations",
        "mutable_task",
        "admission",
        "finalizations",
        "scheduler",
        "leases",
    ]
    assert result.completed_recovery_phases == (
        "retention",
        "finalizations",
        "live_inventory",
        "mutable_tasks",
        "admission",
        "open_effect_authorizations",
        "provider_attempts",
        "b09_attempts",
        "b08_sagas_and_outbox",
        "finalization_sweep",
        "canonical_revalidation",
        "scheduler",
        "leases",
    )


def test_startup_recovery_rejects_duplicate_supplied_inventory(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        with pytest.raises(AdmissionRecoveryError, match="canonical live inventory"):
            coordinator.recover(
                (response.execution_id, response.execution_id),
                startup_authority=startup_authority,
            )


def test_startup_recovery_requires_held_same_root_authority(tmp_path: Path) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with pytest.raises(AdmissionRecoveryError, match="held same-root"):
        coordinator.recover()


def test_startup_authority_lease_serializes_same_root_coordinators(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    first = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )
    second_controller, second_task_store, _second_allocator, second_scheduler = (
        _controller(tmp_path)
    )
    second = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=second_task_store,
        admission=second_controller,
        scheduler=second_scheduler,
        lease_manager=MainSessionLeaseManager(second_task_store),
    )
    gate = PhaseGate("same-root startup authority")
    gate.install_contender_lock_factory_observer(
        monkeypatch,
        store_module,
        "_startup_gate_thread_lock",
        matches=lambda data_root: Path(data_root).absolute() == task_store.data_root,
    )

    def acquire_second() -> str:
        with second.startup_authority():
            return "acquired"

    with ThreadPoolExecutor(max_workers=1) as pool:
        with first.startup_authority():
            future = pool.submit(gate.run_worker, "contender", acquire_second)
            gate.assert_contender_waiting(future, timeout=2)
        assert gate.join(future, timeout=2) == "acquired"


def test_startup_authority_cleanup_failure_releases_same_root_thread_gate(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_store = TaskExecutionStore(tmp_path)
    coordinator = _startup_coordinator_for_store(task_store)
    original_exit = store_module._PinnedDirectoryAuthority.__exit__
    cleanup_failed = False

    def fail_outer_authority_once(authority, exc_type, exc_value, traceback):
        nonlocal cleanup_failed
        result = original_exit(authority, exc_type, exc_value, traceback)
        if not cleanup_failed and len(authority._paths) > 1:
            cleanup_failed = True
            raise PermissionError("startup path authority cleanup failed")
        return result

    monkeypatch.setattr(
        store_module._PinnedDirectoryAuthority,
        "__exit__",
        fail_outer_authority_once,
    )
    with pytest.raises(PermissionError, match="path authority cleanup"):
        with coordinator.startup_authority():
            pass
    assert cleanup_failed

    gate = store_module._startup_gate_thread_lock(task_store.data_root)
    finished = Event()
    acquired: list[bool] = []

    def acquire_from_another_thread() -> None:
        held = gate.acquire(timeout=1)
        acquired.append(held)
        if held:
            gate.release()
        finished.set()

    thread = Thread(target=acquire_from_another_thread, daemon=True)
    thread.start()
    assert finished.wait(timeout=2)
    thread.join(timeout=2)
    assert acquired == [True]


def test_startup_authority_body_error_retains_cleanup_failure_note(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    task_store = TaskExecutionStore(tmp_path)
    coordinator = _startup_coordinator_for_store(task_store)
    original_exit = store_module._PinnedDirectoryAuthority.__exit__
    cleanup_failed = False

    def fail_outer_authority_once(authority, exc_type, exc_value, traceback):
        nonlocal cleanup_failed
        result = original_exit(authority, exc_type, exc_value, traceback)
        if not cleanup_failed and len(authority._paths) > 1:
            cleanup_failed = True
            raise PermissionError("startup path authority cleanup failed")
        return result

    monkeypatch.setattr(
        store_module._PinnedDirectoryAuthority,
        "__exit__",
        fail_outer_authority_once,
    )
    with pytest.raises(RuntimeError, match="startup body failed") as caught:
        with coordinator.startup_authority():
            raise RuntimeError("startup body failed")
    assert cleanup_failed
    assert any(
        "startup path authority cleanup failed" in note
        for note in getattr(caught.value, "__notes__", ())
    )


def test_task_store_exposes_no_raw_startup_completion_bypass(tmp_path: Path) -> None:
    store = TaskExecutionStore(tmp_path)
    coordinator = _startup_coordinator_for_store(store)
    assert not hasattr(store, "_startup_authority_lease")
    assert not hasattr(store, "_complete_startup_handoff")
    assert not hasattr(store, "_b04_execute_startup_recovery")
    assert not hasattr(store, "_b04_issue_handoff_attestation")
    assert not hasattr(store, "_b04_complete_attested_handoff")
    assert not hasattr(coordinator, "_startup_binding")
    assert not hasattr(coordinator, "_phase_issuer")
    assert not hasattr(coordinator, "_run_startup_recovery_operation")
    assert not hasattr(coordinator, "prepare")
    assert not hasattr(coordinator, "recover_downstream")
    assert not hasattr(coordinator, "complete_handoff")
    binding_type = store_module._StartupCoordinatorBinding
    assert not hasattr(binding_type, "acquire")
    assert not hasattr(binding_type, "freeze")
    assert not hasattr(binding_type, "attest_handoff")
    assert not hasattr(binding_type, "complete")
    assert not hasattr(binding_type, "issue_recovery")
    with coordinator.startup_authority() as startup_authority:
        assert not hasattr(startup_authority, "_binding")
        assert not hasattr(startup_authority, "_store_authority")
        assert not hasattr(startup_authority, "run_phase")
        assert not hasattr(startup_authority, "request_handoff")
        ordered_no_op_attempt = {
            "phases": tuple(
                {
                    "phase": phase,
                    "binding_payload": {"raw": True},
                    "source_head_payload": {"raw": True},
                    "runner_ref": f"raw-no-op:{phase}",
                    "runner": lambda: (),
                    "mutation_grants": (),
                }
                for phase in store_module._STARTUP_HANDOFF_REQUIRED_PHASES
            ),
            "expected_final_inventory_json": (
                store._startup_inventory_facts_json()
            ),
            "downstream_receipts_json": canonical_json_bytes([]),
        }
        with pytest.raises(
            AdmissionRecoveryError,
            match="request is not official",
        ):
            store._b04_run_registered_startup_pipeline(
                coordinator,
                startup_authority,
                ordered_no_op_attempt,
            )
    with pytest.raises(StartupAuthorityError, match="has not completed"):
        DurableMainScheduler(store).dispatch_next(
            MainSessionLeaseManager(store),
            lease_owner_ref="raw-store-bypass",
        )

    recovered_store = TaskExecutionStore(tmp_path)
    recovered_coordinator = _startup_coordinator_for_store(recovered_store)
    with recovered_coordinator.startup_authority() as startup_authority:
        result = recovered_coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(
                recovered_coordinator,
                startup_authority,
            ),
        )
    assert result.startup_state == "handoff_complete", result.startup_blockers


def test_startup_registration_binds_only_exact_class_defined_pipeline(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    spoof_type = type(
        "B04StartupRecoveryCoordinator",
        (),
        {
            "__module__": admission_module.__name__,
            "pipeline_runner": staticmethod(lambda **_kwargs: None),
        },
    )
    with pytest.raises(TypeError, match="pipeline_runner"):
        store._register_b04_startup_coordinator(
            spoof_type(),
            pipeline_runner=lambda: None,
        )
    with pytest.raises(
        StartupAuthorityError,
        match="exact B04 coordinator class",
    ):
        store._register_b04_startup_coordinator(spoof_type())

    unconstructed = object.__new__(B04StartupRecoveryCoordinator)
    with pytest.raises(
        StartupAuthorityError,
        match="constructed component facts",
    ):
        store._register_b04_startup_coordinator(unconstructed)

    coordinator = _startup_coordinator_for_store(store)
    shadow_called = False

    def shadow_pipeline(*_args, **_kwargs):
        nonlocal shadow_called
        shadow_called = True
        return None

    with pytest.raises(AdmissionRecoveryError, match="composition is immutable"):
        setattr(
            coordinator,
            "_b04_official_startup_pipeline",
            shadow_pipeline,
        )
    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert not shadow_called
    assert result.startup_state == "handoff_complete", result.startup_blockers


def test_startup_terminal_change_after_last_mutable_recovery_blocks_all_resume(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    lease_manager = MainSessionLeaseManager(task_store)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )
    before = task_store.load_head(response.execution_id)
    original_task_recovery = task_store._recover_task_for_startup
    resumed: list[str] = []

    def recover_task(execution_id: str, *, source_head_sha256: str):
        report = original_task_recovery(
            execution_id,
            source_head_sha256=source_head_sha256,
        )
        _commit_terminal_task(
            task_store,
            execution_id,
            event_prefix="startup-race-terminal",
        )
        return report

    monkeypatch.setattr(task_store, "_recover_task_for_startup", recover_task)
    monkeypatch.setattr(
        controller,
        "recover_pending",
        lambda: resumed.append("admission") or (),
    )
    monkeypatch.setattr(
        scheduler,
        "recover",
        lambda: resumed.append("scheduler") or scheduler.snapshot(),
    )
    monkeypatch.setattr(
        lease_manager,
        "recover",
        lambda _execution_ids: resumed.append("leases") or (),
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(startup_authority=startup_authority)

    assert result.startup_state == "blocked"
    assert result.scheduler is None
    assert resumed == []
    assert result.startup_blockers[0].blocker_kind == "startup_inventory_corrupt"
    assert "ordinary canonical mutation" in result.startup_blockers[0].diagnostic
    assert task_store.load_head(response.execution_id) == before


def test_startup_authority_change_after_scheduler_reconcile_blocks_lease_resume(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    lease_manager = MainSessionLeaseManager(task_store)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )
    before = task_store.load_head(response.execution_id)
    original_scheduler_recovery = scheduler._recover_for_startup
    lease_recovery_started = False

    def recover_scheduler(*, source_head_sha256: str, retire_execution_ids=()):
        recovered = original_scheduler_recovery(
            source_head_sha256=source_head_sha256,
            retire_execution_ids=retire_execution_ids,
        )
        _commit_terminal_task(
            task_store,
            response.execution_id,
            event_prefix="startup-post-scheduler-terminal",
        )
        return recovered

    def recover_leases(
        _execution_ids: tuple[str, ...],
        *,
        _startup_source_heads=None,
    ):
        del _startup_source_heads
        nonlocal lease_recovery_started
        lease_recovery_started = True
        return ()

    monkeypatch.setattr(
        scheduler,
        "_recover_for_startup",
        recover_scheduler,
    )
    monkeypatch.setattr(lease_manager, "recover", recover_leases)

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )

    assert result.startup_state == "blocked"
    assert result.scheduler is None
    assert not lease_recovery_started
    assert "scheduler" not in result.completed_recovery_phases
    assert result.startup_blockers[0].blocker_kind == (
        "authority_changed_during_recovery"
    )
    assert "ordinary canonical mutation" in result.startup_blockers[0].diagnostic
    assert task_store.load_head(response.execution_id) == before


def test_startup_terminal_inventory_blocks_scheduler_recovery(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    projection, _inbox = task_store.canonical_projections(response.execution_id)
    task = projection.task_execution
    main = projection.main_agent
    assert task is not None and main is not None
    terminal_task = task.model_copy(
        update={
            "lifecycle_state": TaskLifecycleState.TERMINAL,
            "terminal_disposition": TerminalDisposition.CANCELLED,
            "phase": TaskPhase.RECONCILING,
            "ledger_sequence": 2,
            "final_ledger_record_id": "final-pending",
            "updated_at_unix_ms": task.updated_at_unix_ms + 1,
        }
    )
    terminal_main = main.model_copy(
        update={
            "state": AgentLogicalState.FINALIZING,
            "updated_at_unix_ms": main.updated_at_unix_ms + 1,
        }
    )
    owner = main.identity.as_ref()
    task_store.commit(
        response.execution_id,
        (
            LedgerEvent.create(
                event_id="startup-terminal-task",
                event_type=TASK_SNAPSHOT_EVENT,
                payload=terminal_task.model_dump(mode="json"),
                task_execution_id=response.execution_id,
                agent_owner=owner,
                occurred_at_unix_ms=terminal_task.updated_at_unix_ms,
            ),
            LedgerEvent.create(
                event_id="startup-terminal-main",
                event_type=MAIN_AGENT_SNAPSHOT_EVENT,
                payload=terminal_main.model_dump(mode="json"),
                task_execution_id=response.execution_id,
                agent_owner=owner,
                occurred_at_unix_ms=terminal_main.updated_at_unix_ms,
            ),
        ),
        expected_sequence=1,
        expected_generation=0,
        idempotency_key="startup-terminal",
        committed_at_unix_ms=terminal_task.updated_at_unix_ms,
    )
    scheduler_recovered = False

    def recover_scheduler(*, source_head_sha256: str):
        del source_head_sha256
        nonlocal scheduler_recovered
        scheduler_recovered = True
        return scheduler.snapshot()

    monkeypatch.setattr(
        scheduler,
        "_recover_for_startup",
        recover_scheduler,
    )
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(startup_authority=startup_authority)
    assert result.startup_state == "blocked"
    assert result.scheduler is None
    assert not scheduler_recovered
    assert result.startup_blockers[0].blocker_kind == (
        "terminal_finalization_pending"
    )


def test_startup_phase_tokens_reject_forgery_release_and_reuse(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with pytest.raises(AdmissionRecoveryError, match="issuer is not trusted"):
        admission_module._B04StartupAuthorityLease(coordinator)

    with coordinator.startup_authority() as startup_authority:
        released_port = _startup_downstream(coordinator, startup_authority)
    with pytest.raises(AdmissionRecoveryError, match="held same-root"):
        coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=released_port,
        )

    reuse_root = tmp_path / "reuse"
    reused_controller, reused_store, _allocator, reused_scheduler = _controller(
        reuse_root
    )
    reused = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(reuse_root),
        task_store=reused_store,
        admission=reused_controller,
        scheduler=reused_scheduler,
        lease_manager=MainSessionLeaseManager(reused_store),
    )
    with reused.startup_authority() as startup_authority:
        result = reused.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(reused, startup_authority),
        )
        assert result.startup_state == "handoff_complete"
        with pytest.raises(StartupAuthorityError, match="already consumed"):
            reused.recover(
                startup_authority=startup_authority,
                downstream_port=_startup_downstream(reused, startup_authority),
            )


def test_blocked_startup_result_is_not_a_post_release_dispatch_capability(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    lease_manager = MainSessionLeaseManager(task_store)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(startup_authority=startup_authority)
    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == (
        "downstream_recovery_not_composed"
    )

    with pytest.raises(StartupAuthorityError, match="has not completed"):
        scheduler.dispatch_next(
            lease_manager,
            lease_owner_ref="worker-after-blocked-startup",
            observed_wall_clock_unix_ms=1_777_000_000_100,
        )


def test_startup_gate_serializes_concurrent_fresh_dispatch_until_handoff(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    lease_manager = MainSessionLeaseManager(
        task_store, wall_clock=lambda: 1_777_000_000_100
    )
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )
    gate = PhaseGate("fresh dispatch startup handoff")
    gate.install_contender_lock_factory_observer(
        monkeypatch,
        store_module,
        "_startup_gate_thread_lock",
        matches=lambda data_root: Path(data_root).absolute() == task_store.data_root,
    )

    def dispatch():
        return scheduler.dispatch_next(
            lease_manager,
            lease_owner_ref="worker-concurrent",
            observed_wall_clock_unix_ms=1_777_000_000_100,
        )

    with ThreadPoolExecutor(max_workers=1) as pool:
        with coordinator.startup_authority() as startup_authority:
            future = pool.submit(gate.run_worker, "contender", dispatch)
            gate.assert_contender_waiting(future, timeout=2)
            result = coordinator.recover(
                startup_authority=startup_authority,
                downstream_port=_startup_downstream(coordinator, startup_authority),
            )
            assert result.startup_state == "handoff_complete"
            gate.assert_contender_waiting(future, timeout=2)
        fence = gate.join(future, timeout=2)
    assert fence is not None
    assert fence.task_execution_id == response.execution_id


def test_historical_admission_response_cannot_authorize_new_inventory(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    task_path = task_store.task_path(response.execution_id)
    parked = tmp_path / "parked-task"
    os.replace(task_path, parked)
    def recover_and_restore_historical_task(
        *, startup_source_head_sha256: str | None = None
    ):
        del startup_source_head_sha256
        os.replace(parked, task_path)
        return admission_module._AdmissionRecoveryBatch(
            responses=(response,),
            publications=(),
        )

    monkeypatch.setattr(
        controller,
        "_recover_pending_with_publications",
        recover_and_restore_historical_task,
    )
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == (
        "authority_changed_during_recovery"
    )
    assert "exactly authorized" in (result.startup_blockers[0].diagnostic or "")


def test_historical_admission_missing_task_without_final_ledger_blocks_startup(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    os.replace(task_store.task_path(response.execution_id), tmp_path / "lost-task")
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == "startup_inventory_corrupt"
    assert "lacks both live Task and FinalLedger" in (
        result.startup_blockers[0].diagnostic or ""
    )


def test_admission_head_advance_after_new_publication_blocks_startup(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    def crash_after_intent(stage: str, _execution_id: str) -> None:
        if stage == "after_intent_commit":
            raise RuntimeError("simulated admission interruption")

    crashing, _store, _allocator, _scheduler = _controller(
        tmp_path,
        fault=crash_after_intent,
    )
    with pytest.raises(RuntimeError, match="interruption"):
        crashing.submit(_request(), origin=_origin())

    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    original = controller._recover_pending_with_publications
    published_execution_ids: list[str] = []

    def recover_then_advance_head(
        *, startup_source_head_sha256: str | None = None
    ):
        batch = original(
            startup_source_head_sha256=startup_source_head_sha256
        )
        assert len(batch.publications) == 1
        published_execution_ids.append(batch.publications[0].task_execution_id)
        _commit_terminal_task(
            task_store,
            batch.publications[0].task_execution_id,
            event_prefix="advance-after-publication",
        )
        return batch

    monkeypatch.setattr(
        controller,
        "_recover_pending_with_publications",
        recover_then_advance_head,
    )
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == "startup_inventory_corrupt"
    assert "ordinary canonical mutation" in (
        result.startup_blockers[0].diagnostic or ""
    )
    assert len(published_execution_ids) == 1
    publication = task_store.load_head(published_execution_ids[0])
    assert publication.sequence == 1


def test_startup_consistent_cut_surfaces_middle_inventory_corruption(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    for execution_id in ("task-a", "task-b"):
        task_store.commit(
            execution_id,
            (
                LedgerEvent.create(
                    event_id=f"{execution_id}-fact",
                    event_type="test.fact",
                    payload={"execution_id": execution_id},
                    task_execution_id=execution_id,
                    occurred_at_unix_ms=1,
                ),
            ),
            expected_sequence=0,
            expected_generation=0,
            idempotency_key=f"{execution_id}-fact",
            committed_at_unix_ms=1,
        )
    second_transaction = next(
        (task_store.task_path("task-b") / "ledger").glob("*.json")
    )
    original = task_store._startup_authority_snapshot
    calls = 0

    def snapshot_then_corrupt(execution_id: str):
        nonlocal calls
        result = original(execution_id)
        calls += 1
        if calls == 1:
            second_transaction.write_bytes(b"{")
        return result

    monkeypatch.setattr(
        task_store,
        "_startup_authority_snapshot",
        snapshot_then_corrupt,
    )
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(startup_authority=startup_authority)
    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == "startup_inventory_corrupt"
    assert result.startup_blockers[0].diagnostic


def test_fresh_dispatch_and_takeover_are_blocked_inside_downstream_until_handoff(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    manager = MainSessionLeaseManager(task_store)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=manager,
    )
    with coordinator.startup_authority() as startup_authority:
        with pytest.raises(StartupAuthorityError, match="authority is released"):
            scheduler.dispatch_next(manager, lease_owner_ref="same-thread-before-prepare")
        with pytest.raises(StartupAuthorityError, match="authority is released"):
            manager.takeover_expired(
                response.execution_id,
                lease_owner_ref="same-thread-before-downstream",
            )
        with pytest.raises(TypeError):
            coordinator._compose_downstream_recovery_port(
                startup_authority=startup_authority,
                recover_open_effect_authorizations=lambda _execution_ids: None,
            )
        port = _startup_downstream(coordinator, startup_authority)
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=port,
        )
        assert result.startup_state == "handoff_complete"
        with pytest.raises(StartupAuthorityError, match="authority is released"):
            scheduler.dispatch_next(
                manager,
                lease_owner_ref="completed-but-still-held",
            )
    fence = scheduler.dispatch_next(manager, lease_owner_ref="after-handoff")
    assert fence is not None


def test_downstream_recovery_capability_cannot_authorize_normal_lease_renewal(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    manager = MainSessionLeaseManager(
        task_store,
        wall_clock=lambda: 1_777_000_000_000,
    )
    first_startup = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=manager,
    )
    with first_startup.startup_authority() as startup_authority:
        ready = first_startup.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(
                first_startup,
                startup_authority,
            ),
        )
    assert ready.startup_state == "handoff_complete"
    lease = scheduler.dispatch_next(
        manager,
        lease_owner_ref="worker-1",
        observed_wall_clock_unix_ms=1_777_000_000_000,
    )
    assert lease is not None
    before = task_store.load_head(response.execution_id)

    def attempt_normal_renew(_adapter, _execution_ids) -> None:
        manager.renew(
            response.execution_id,
            expected_ledger_sequence=lease.ledger_sequence,
            generation=lease.generation,
            lease_id=lease.lease_id,
            lease_owner_ref=lease.lease_owner_ref,
            command_id="renew-from-downstream",
            observed_wall_clock_unix_ms=1_777_000_000_001,
        )

    monkeypatch.setattr(
        admission_module._B04OpenEffectRecoveryAdapter,
        "recover",
        attempt_normal_renew,
    )
    restart = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=manager,
    )
    with restart.startup_authority() as startup_authority:
        result = restart.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(restart, startup_authority),
        )
    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == "downstream_recovery_failed"
    assert task_store.load_head(response.execution_id) == before


def test_startup_capability_does_not_authorize_ordinary_store_aux_or_final_writes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    assert response.main_agent_identity is not None
    reservation = allocator.main_reservation_for_task(
        namespace="person/workbench",
        task_execution_id=response.execution_id,
    )
    assert reservation is not None
    manager = MainSessionLeaseManager(task_store)
    final_store = FinalLedgerStore(tmp_path)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=final_store,
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=manager,
    )
    attempted: list[str] = []
    rejected_specialized: list[str] = []

    def file_snapshot(root: Path) -> dict[str, bytes]:
        return {
            path.relative_to(root).as_posix(): path.read_bytes()
            for path in root.rglob("*")
            if path.is_file()
        }

    def try_ordinary_writes(_adapter, _execution_ids) -> None:
        execution_id = response.execution_id
        assert execution_id is not None
        head = task_store.load_head(execution_id)
        before_task = file_snapshot(task_store.task_path(execution_id))
        before_final = file_snapshot(final_store.root)
        before_identity = file_snapshot(allocator.root)
        before_admission = file_snapshot(controller._root)
        before_scheduler = file_snapshot(scheduler._root)
        operations = {
            "commit": lambda: task_store.commit(
                execution_id,
                (
                    LedgerEvent.create(
                        event_id="startup-ordinary-commit",
                        event_type="test.startup.ordinary",
                        payload={"blocked": True},
                        task_execution_id=execution_id,
                        occurred_at_unix_ms=1_777_000_000_200,
                    ),
                ),
                expected_sequence=head.sequence,
                expected_generation=head.generation,
                idempotency_key="startup-ordinary-commit",
                committed_at_unix_ms=1_777_000_000_200,
            ),
            "checkpoint": lambda: task_store.save_checkpoint(
                execution_id,
                expected_sequence=head.sequence,
                expected_generation=head.generation,
                expected_checkpoint_payload_sha256=None,
                checkpoint_kind="test",
                payload={"blocked": True},
                created_at_unix_ms=1_777_000_000_200,
            ),
            "artifact": lambda: task_store.put_artifact(
                execution_id,
                b"blocked",
                media_type="application/octet-stream",
            ),
            "rebuild_projections": lambda: task_store.rebuild_projections(
                execution_id
            ),
            "load_projections": lambda: task_store.load_projections(
                execution_id
            ),
            "load_checkpoint": lambda: task_store.load_checkpoint(execution_id),
            "recover_all": task_store.recover_all,
            "cleanup_target": lambda: final_store.complete_cleanup_target(
                final_record_id="final-missing",
                target_ref="target-missing",
            ),
            "continue_cleanup": lambda: final_store.continue_live_cleanup(
                final_record_id="final-missing",
                task_store=task_store,
            ),
            "name_cleanup": lambda: final_store.complete_main_name_lease(
                final_record_id="final-missing",
                identity_allocator=object(),
            ),
            "finalizations": lambda: final_store.recover_finalizations(
                task_store=task_store
            ),
            "weekly_prune": lambda: final_store.prune_previous_weeks(
                now_local=datetime(2026, 8, 30, tzinfo=timezone.utc),
                task_store=task_store,
            ),
            "identity_load_projection": lambda: allocator.load_projection(
                "person/workbench"
            ),
            "identity_rebuild_projection": lambda: allocator.rebuild_projection(
                "person/workbench"
            ),
            "identity_allocate_hlc": lambda: allocator.allocate_hlc(
                "person/workbench",
                wall_clock="20260826T000000000000Z",
                idempotency_key="startup-ordinary-hlc",
            ),
            "identity_reserve_main": lambda: allocator.reserve_main(
                namespace="person/workbench",
                task_execution_id=execution_id,
                scoped_external_idempotency_key=(
                    reservation.scoped_external_idempotency_key
                ),
                catalog=controller.name_catalog.snapshots_for_allocator(
                    pool=NamePool.MAIN
                ),
                wall_clock="20260826T000000000000Z",
            ),
            "identity_reserve_child": lambda: allocator.reserve_child(
                namespace="person/workbench",
                task_execution_id=execution_id,
                parent_main_agent=response.main_agent_identity.as_ref(),
                assignment_id="startup-ordinary-child",
                slot_index=0,
                catalog=(),
                wall_clock="20260826T000000000000Z",
            ),
            "identity_mark_published": lambda: allocator.mark_published(
                namespace="person/workbench",
                reservation_id=reservation.reservation_id,
                task_ledger_sequence=1,
                task_store=task_store,
            ),
            "identity_compensate_child": lambda: (
                allocator.compensate_unpublished_child(
                    namespace="person/workbench",
                    reservation_id=reservation.reservation_id,
                    task_store=task_store,
                )
            ),
            "identity_release_name": lambda: allocator.release_name(
                namespace="person/workbench",
                lease_id=reservation.name_lease.lease_id,
                reason=(
                    NameLeaseReleaseReason.FINAL_LEDGER_CLEANUP_COMPLETE
                ),
            ),
            "identity_record_release_failure": lambda: (
                allocator.record_release_failure(
                    namespace="person/workbench",
                    lease_id=reservation.name_lease.lease_id,
                    error_code="startup-ordinary",
                )
            ),
            "admission_submit": lambda: controller.submit(
                _request(),
                origin=_origin(),
            ),
            "admission_recover": controller.recover_pending,
            "scheduler_reserve": lambda: scheduler.reserve_admission_ordinal(
                "f" * 64
            ),
            "scheduler_abandon": lambda: scheduler.abandon_admission_ordinal(
                reservation.scoped_external_idempotency_key,
                1,
            ),
            "scheduler_enqueue": lambda: scheduler.enqueue_admitted(
                execution_id,
                scoped_key=reservation.scoped_external_idempotency_key,
                admission_ordinal=1,
            ),
            "scheduler_recover": scheduler.recover,
            "scheduler_notify": lambda: scheduler.notify_lifecycle_change(
                execution_id
            ),
        }
        for name, operation in operations.items():
            with pytest.raises(
                StartupAuthorityError,
                match="ordinary canonical mutation",
            ):
                operation()
            attempted.append(name)
        specialized_operations = {
            "identity": lambda: allocator._reserve_main_for_startup(
                namespace="person/workbench",
                task_execution_id=execution_id,
                scoped_external_idempotency_key=(
                    reservation.scoped_external_idempotency_key
                ),
                catalog=controller.name_catalog.snapshots_for_allocator(
                    pool=NamePool.MAIN
                ),
                wall_clock="20260826T000000000000Z",
                source_head_sha256=head.transaction_sha256,
            ),
            "admission": lambda: (
                controller._recover_pending_with_publications(
                    startup_source_head_sha256=(
                        controller._startup_recovery_source_head_sha256()
                    )
                )
            ),
            "scheduler": lambda: scheduler._recover_for_startup(
                source_head_sha256=(
                    scheduler._startup_recovery_source_head_sha256()
                )
            ),
        }
        for name, operation in specialized_operations.items():
            with pytest.raises(
                StartupAuthorityError,
                match="not authorized",
            ):
                operation()
            rejected_specialized.append(name)
        assert task_store.load_head(execution_id) == head
        assert file_snapshot(task_store.task_path(execution_id)) == before_task
        assert file_snapshot(final_store.root) == before_final
        assert file_snapshot(allocator.root) == before_identity
        assert file_snapshot(controller._root) == before_admission
        assert file_snapshot(scheduler._root) == before_scheduler

    monkeypatch.setattr(
        admission_module._B04OpenEffectRecoveryAdapter,
        "recover",
        try_ordinary_writes,
    )
    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )
    assert result.startup_state == "handoff_complete"
    assert attempted == [
        "commit",
        "checkpoint",
        "artifact",
        "rebuild_projections",
        "load_projections",
        "load_checkpoint",
        "recover_all",
        "cleanup_target",
        "continue_cleanup",
        "name_cleanup",
        "finalizations",
        "weekly_prune",
        "identity_load_projection",
        "identity_rebuild_projection",
        "identity_allocate_hlc",
        "identity_reserve_main",
        "identity_reserve_child",
        "identity_mark_published",
        "identity_compensate_child",
        "identity_release_name",
        "identity_record_release_failure",
        "admission_submit",
        "admission_recover",
        "scheduler_reserve",
        "scheduler_abandon",
        "scheduler_enqueue",
        "scheduler_recover",
        "scheduler_notify",
    ]
    assert rejected_specialized == ["identity", "admission", "scheduler"]


@pytest.mark.parametrize("damage", ("deleted", "corrupt", "partial"))
def test_startup_state_damage_blocks_restart_fresh_work(
    tmp_path: Path,
    damage: str,
) -> None:
    root = tmp_path / damage
    store = TaskExecutionStore(root)
    _complete_store_startup_handoff(store)
    state_path = root / "task_state_v2" / ".locks" / "startup-authority-state.json"
    if damage == "deleted":
        state_path.unlink()
    elif damage == "corrupt":
        state_path.write_bytes(b"{}")
    else:
        state_path.write_bytes(b'{"schema_version":"2.0"')

    with pytest.raises(StartupAuthorityError):
        TaskExecutionStore(root)


def test_old_ready_replay_and_missing_legacy_state_fail_closed(
    tmp_path: Path,
) -> None:
    replay_root = tmp_path / "replay"
    store = TaskExecutionStore(replay_root)
    _complete_store_startup_handoff(store)
    state_path = (
        replay_root
        / "task_state_v2"
        / ".locks"
        / "startup-authority-state.json"
    )
    old_ready = state_path.read_bytes()
    replay_coordinator = _startup_coordinator_for_store(store)
    with replay_coordinator.startup_authority():
        pass
    state_path.write_bytes(old_ready)
    with pytest.raises(StartupAuthorityError, match="inconsistent"):
        TaskExecutionStore(replay_root)

    legacy_root = tmp_path / "legacy"
    legacy_root.mkdir()
    (legacy_root / "preexisting-durable.json").write_text("{}", encoding="utf-8")
    legacy = TaskExecutionStore(legacy_root)
    assert not (
        legacy_root
        / "task_state_v2"
        / ".locks"
        / "startup-authority-state.json"
    ).exists()
    legacy_coordinator = _startup_coordinator_for_store(legacy)
    with pytest.raises(StartupAuthorityError, match="journal is missing"):
        with legacy_coordinator.startup_authority():
            pass


def test_ready_record_without_current_process_token_blocks_new_runtime_instance(
    tmp_path: Path,
) -> None:
    store = TaskExecutionStore(tmp_path)
    _complete_store_startup_handoff(store)
    store_module._invalidate_handoff_token(store.data_root)
    restarted = TaskExecutionStore(tmp_path)
    scheduler = DurableMainScheduler(restarted)
    with pytest.raises(StartupAuthorityError, match="has not completed"):
        scheduler.dispatch_next(
            MainSessionLeaseManager(restarted),
            lease_owner_ref="new-process-simulation",
        )


def test_downstream_requires_sealed_exact_root_complete_composition(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    response = controller.submit(_request(), origin=_origin())
    assert response.execution_id is not None
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    with coordinator.startup_authority() as startup_authority:
        blocked = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_StartupDownstream(),
        )
    assert blocked.startup_state == "blocked"
    assert blocked.startup_blockers[0].blocker_kind == (
        "downstream_recovery_not_composed"
    )

    other_root = tmp_path / "foreign"
    foreign_controller, foreign_store, _allocator, foreign_scheduler = _controller(
        other_root
    )
    del foreign_controller, foreign_scheduler
    with coordinator.startup_authority() as startup_authority:
        with pytest.raises(
            AdmissionRecoveryError,
            match="foreign or incomplete",
        ):
                coordinator._compose_downstream_recovery_port(
                    startup_authority=startup_authority,
                    effect_queue=DurableEffectClaimQueue(foreign_store.data_root),
                    provider_recovery_port=None,
                    b09_gateways={},
                    b08_controllers={},
                )

    with coordinator.startup_authority() as startup_authority:
        stale_port = _startup_downstream(coordinator, startup_authority)
    with coordinator.startup_authority() as startup_authority:
        stale_result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=stale_port,
        )
    assert stale_result.startup_state == "blocked"
    assert stale_result.startup_blockers[0].blocker_kind == (
        "downstream_recovery_not_composed"
    )

    with coordinator.startup_authority() as startup_authority:
        receipt_port = _startup_downstream(coordinator, startup_authority)
        assert not hasattr(receipt_port, "run_phase")
        assert not hasattr(receipt_port, "_receipts")
        closed_result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=receipt_port,
        )
    assert closed_result.startup_state == "handoff_complete"


def test_standalone_startup_blocks_candidate_recovery_without_kernel_resolver(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    final_store = FinalLedgerStore(tmp_path)
    lease_manager = MainSessionLeaseManager(task_store)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=final_store,
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=lease_manager,
    )

    class Candidate:
        task_execution_id = "candidate-task"
        candidate_id = "candidate-id"

    source_head = "c" * 64
    recovery_calls = []

    def recover_finalizations(**values):
        recovery_calls.append(values)
        return ()

    monkeypatch.setattr(
        final_store,
        "_startup_finalization_source_head_sha256",
        lambda **_kwargs: source_head,
    )
    monkeypatch.setattr(
        final_store,
        "list_final_candidates",
        lambda: (Candidate(),),
    )
    monkeypatch.setattr(
        final_store,
        "_recover_finalizations_for_startup",
        recover_finalizations,
    )

    with coordinator.startup_authority() as startup_authority:
        result = coordinator.recover(
            startup_authority=startup_authority,
            downstream_port=_startup_downstream(coordinator, startup_authority),
        )

    assert result.startup_state == "blocked"
    assert result.startup_blockers[0].blocker_kind == "startup_inventory_corrupt"
    assert "original kernel authority resolver" in result.startup_blockers[0].diagnostic
    assert recovery_calls == []


def test_startup_coordinator_rejects_mutated_finalization_resolver(
    tmp_path: Path,
) -> None:
    controller, task_store, _allocator, scheduler = _controller(tmp_path)
    coordinator = B04StartupRecoveryCoordinator(
        final_store=FinalLedgerStore(tmp_path),
        task_store=task_store,
        admission=controller,
        scheduler=scheduler,
        lease_manager=MainSessionLeaseManager(task_store),
    )

    class FakeResolver:
        @staticmethod
        def verify_candidate(_candidate) -> None:
            return None

    fake = FakeResolver()
    with pytest.raises(AdmissionRecoveryError, match="composition is immutable"):
        coordinator.finalization_resolver = fake

    object.__setattr__(coordinator, "finalization_resolver", fake)
    with pytest.raises(AdmissionRecoveryError, match="original kernel authority resolver"):
        coordinator._candidate_verifier_for_startup()
