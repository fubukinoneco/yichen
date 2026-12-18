from __future__ import annotations

from dataclasses import asdict, dataclass
from typing import Final, Literal


VerificationLayer = Literal[
    "semantic",
    "durable",
    "recovery",
    "native_serial",
]
ConcurrencyPolicy = Literal[
    "parallel_safe",
    "isolated_root",
    "serial_process_global",
]

VERIFICATION_LAYERS: Final[tuple[VerificationLayer, ...]] = (
    "semantic",
    "durable",
    "recovery",
    "native_serial",
)
RISK_AREAS: Final[tuple[str, ...]] = (
    "B01",
    "B02",
    "B03",
    "B04",
    "B05",
    "B06",
    "B07",
    "B08",
    "B09",
    "B12",
    "B14A",
    "G1",
)
CONCURRENCY_POLICIES: Final[tuple[ConcurrencyPolicy, ...]] = (
    "parallel_safe",
    "isolated_root",
    "serial_process_global",
)

# V0 first recorded 36 test modules and 645 nodes in this subtree. That early
# inventory included verification-infrastructure tests, so it is not a product
# count, a formal whole-Workbench G1 result, or a collection lock.
V0_INITIAL_COLLECTED_MODULE_COUNT: Final = 36
V0_INITIAL_COLLECTED_NODE_COUNT: Final = 645

ALLOWED_PRODUCT_SKIP_REASONS: Final[tuple[str, ...]] = (
    "requires native Windows handles",
    "requires Windows CRT adoption",
    "requires native Windows byte locks",
    "Windows junction contract",
    "Windows junction creation is unavailable",
    "Windows no-share-delete contract",
    "requires Windows and YICHEN_RUN_BUNDLED_0_8B_CPU_SMOKE=1; pinned assets must already exist",
)
ALLOWED_PRODUCT_SKIP_REASON_PREFIXES: Final[tuple[str, ...]] = (
    "directory symlinks are unavailable:",
)
PRODUCT_XFAIL_ALLOWED: Final = False


@dataclass(frozen=True, slots=True)
class ModuleVerification:
    module_file: str
    primary_layer: VerificationLayer
    risk_areas: tuple[str, ...]
    concurrency: ConcurrencyPolicy
    isolation: tuple[str, ...]
    rationale: str
    infrastructure: bool = False

    def as_json(self) -> dict[str, object]:
        payload = asdict(self)
        payload["module_kind"] = "infrastructure" if self.infrastructure else "product"
        return payload


MatrixRole = Literal["authority", "complementary", "characterization"]


@dataclass(frozen=True, slots=True)
class CoreInvariant:
    invariant_id: str
    batch: str
    mechanism: str
    authority_nodeids: tuple[str, ...]

    def as_json(self) -> dict[str, object]:
        return asdict(self)


@dataclass(frozen=True, slots=True)
class NodeLayerOverride:
    nodeid: str
    effective_layer: VerificationLayer
    rationale: str


@dataclass(frozen=True, slots=True)
class ExternalG1Evidence:
    evidence_id: str
    command: str
    evidence_layer: str
    v0_status: Literal["reused_not_rerun_v0"] = "reused_not_rerun_v0"
    node_backed: bool = False

    def as_json(self) -> dict[str, object]:
        return asdict(self)


def _module(
    module_file: str,
    primary_layer: VerificationLayer,
    risk_areas: tuple[str, ...],
    concurrency: ConcurrencyPolicy,
    isolation: tuple[str, ...],
    rationale: str,
    *,
    infrastructure: bool = False,
) -> ModuleVerification:
    return ModuleVerification(
        module_file=module_file,
        primary_layer=primary_layer,
        risk_areas=(*risk_areas, "G1") if "G1" not in risk_areas else risk_areas,
        concurrency=concurrency,
        isolation=isolation,
        rationale=rationale,
        infrastructure=infrastructure,
    )


_SEMANTIC = "parallel_safe"
_ROOT = "isolated_root"
_SERIAL = "serial_process_global"
_NO_SHARED_STATE = ("no shared mutable process or filesystem state",)
_TMP_ROOT = ("unique pytest temporary root per execution channel",)
_PROCESS_GLOBAL = (
    "exclusive process-global/native authority",
    "unique pytest temporary root",
)


MODULE_VERIFICATION: Final[dict[str, ModuleVerification]] = {
    entry.module_file: entry
    for entry in (
        _module(
            "test_admission.py",
            "recovery",
            ("B01", "B04"),
            _ROOT,
            _TMP_ROOT,
            "Admission intent, startup ordering, authority handoff, and replay failure windows.",
        ),
        _module(
            "test_artifacts.py",
            "recovery",
            ("B03", "B07", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Artifact/projection commit crash windows reopen from canonical provenance and digest.",
        ),
        _module(
            "test_budget.py",
            "recovery",
            ("B06", "B08"),
            _ROOT,
            _TMP_ROOT,
            "Budget response loss, replay, concurrent settlement, tranche, and liability recovery.",
        ),
        _module(
            "test_child_delivery_recovery.py",
            "recovery",
            ("B08",),
            _ROOT,
            _TMP_ROOT,
            "Child result commit-before-notify, inbox/outbox replay, missing report, and slot release.",
        ),
        _module(
            "test_child_coordination_tool.py",
            "native_serial",
            ("B03", "B08", "B09"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Production registration and the frozen B09 route let Main observe its live and post-final Child ledger without cross-owner disclosure or parent re-entry.",
        ),
        _module(
            "test_child_runtime_production.py",
            "native_serial",
            ("B02", "B04", "B05", "B08"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Production child runtime covers capacity preflight, spawned processes, durable terminal consumption, and retryable physical release.",
        ),
        _module(
            "test_compaction.py",
            "recovery",
            ("B07",),
            _ROOT,
            _TMP_ROOT,
            "Checkpoint crash/reopen preserves the model-written rolling note, its exact transport-release obligation, and configured bounds.",
        ),
        _module(
            "test_composition.py",
            "recovery",
            ("B01", "B04", "B07", "B08"),
            _ROOT,
            _TMP_ROOT,
            "One-kernel authority composition and shared-root ownership survive restart/response loss.",
        ),
        _module(
            "test_component_consumer_provider_config.py",
            "native_serial",
            ("B02", "B03"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Test-only provider bootstrap and cleanup preserve synthetic source bytes, fixed-code feedback, and exited-process ownership under process-global fault injection; no provider or Task is dispatched.",
            infrastructure=True,
        ),
        _module(
            "test_config_credentials.py",
            "recovery",
            ("B02", "B03"),
            _ROOT,
            _TMP_ROOT,
            "Channels/search/secrets migration, crash recovery, byte idempotence, and partial-write rejection.",
        ),
        _module(
            "test_provider_management.py",
            "recovery",
            ("B02", "B03"),
            _ROOT,
            _TMP_ROOT,
            "Current-person V2 provider catalog CAS, secret-free credential projections, replay fences, and configured-model preservation.",
        ),
        _module(
            "test_config_models.py",
            "durable",
            ("B02", "B03"),
            _ROOT,
            _TMP_ROOT,
            "Revisioned model settings, legacy migration, and expected-revision single-writer updates.",
        ),
        _module(
            "test_consultation.py",
            "recovery",
            ("B04", "B05"),
            _ROOT,
            _TMP_ROOT,
            "Authenticated consultation prepared-crash recovery fences generation and resume state.",
        ),
        _module(
            "test_contracts.py",
            "semantic",
            ("B01", "B12"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Canonical v2 and progressive web disclosure contract shape is deterministic.",
        ),
        _module(
            "test_effect_queue.py",
            "recovery",
            ("B03", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Durable effect claims and restart replay preserve single-writer execution.",
        ),
        _module(
            "test_execution_authority.py",
            "native_serial",
            ("B05", "B06", "B07", "B09", "B12"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Per-Task admission materialization owns tool budgets, durable disclosure, and web runtime authority.",
        ),
        _module(
            "test_final_records.py",
            "recovery",
            ("B03", "B04", "B08"),
            _ROOT,
            _TMP_ROOT,
            "FinalLedger post-commit, cleanup, retention, live-root, and name-release crash recovery.",
        ),
        _module(
            "test_final_evidence_lineage.py",
            "semantic",
            ("B05", "B07"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Terminal self-review binds the autonomous loop's completed work and exact durable task artifacts without duplicate action-local citation.",
        ),
        _module(
            "test_finalization.py",
            "recovery",
            ("B03", "B04", "B08"),
            _ROOT,
            _TMP_ROOT,
            "Durable final candidates, canonical Main-session release, terminal publication, and cleanup continuation are exercised across crash windows.",
        ),
        _module(
            "test_terminal_reports.py",
            "recovery",
            ("B03", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "FinalLedger-derived terminal reports, durable acknowledgement replay, and retention settlement share one canonical root.",
        ),
        _module(
            "test_fresh_process_observer.py",
            "semantic",
            (),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "The observer protocol validates ordered stages and diagnostics without spawning a child.",
            infrastructure=True,
        ),
        _module(
            "test_identity_allocator.py",
            "recovery",
            ("B02", "B03", "B04", "B08"),
            _ROOT,
            _TMP_ROOT,
            "HLC identity/name ownership restarts and recovers corrupt durable projections.",
        ),
        _module(
            "test_kernel.py",
            "native_serial",
            ("B01", "B03", "B04", "B05", "B06", "B07", "B08", "B09", "B12"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Unique production kernel assembly includes fresh-process provider, child, and web recovery.",
        ),
        _module(
            "test_leases.py",
            "recovery",
            ("B03", "B04"),
            _ROOT,
            _TMP_ROOT,
            "Generation and lease takeover/recovery fence stale owners through durable state.",
        ),
        _module(
            "test_lifecycle.py",
            "recovery",
            ("B03", "B04"),
            _ROOT,
            _TMP_ROOT,
            "Task transitions, cancellation, terminal barriers, replay, and fresh-store restart recovery.",
        ),
        _module(
            "test_main_agent.py",
            "recovery",
            ("B04", "B05", "B08"),
            _ROOT,
            _TMP_ROOT,
            "Main proposal authority and consultation/child recovery close prepared crash states.",
        ),
        _module(
            "test_management_catalog.py",
            "recovery",
            ("B02", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Single v2_control desired catalog CAS, idempotency, immutable Skill assets, and restart integrity.",
        ),
        _module(
            "test_managed_provider_generation.py",
            "semantic",
            ("B05", "B07"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Ordinary provider messages decode through one local proposal and authority contract.",
        ),
        _module(
            "test_managed_runtime.py",
            "semantic",
            ("B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Managed desired catalog materializes only exact available runtime bindings.",
        ),
        _module(
            "test_task_package_materialization.py",
            "semantic",
            ("B09", "B14A"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Task-local package loans reuse exact runtime bindings without opening a persistent catalog.",
        ),
        _module(
            "test_tool_package_json_delivery.py",
            "native_serial",
            ("B06", "B09", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Explicit JSON-only delivery preserves legacy wire digests and complete outcomes; its process-global file/shell interception guard requires serial isolation.",
        ),
        _module(
            "test_task_tool_transport.py",
            "semantic",
            ("B09", "B14A"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Private host routes preserve exact task/tool results and release only their borrowed caller capability.",
        ),
        _module(
            "test_task_tool_prepare.py",
            "semantic",
            ("B06", "B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Private preparation derives exact JSON-only package and reservation contracts from an authenticated caller without catalog writes or task admission.",
        ),
        _module(
            "test_module_task_authorization.py",
            "semantic",
            ("B06", "B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Native Module session authorization preserves the six Task operations, original preparation and isolated caller scopes without recovery or persistent catalogs.",
        ),
        _module(
            "test_browser_service_transport.py",
            "semantic",
            ("B09", "B14A"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "BrowserService uses the single authenticated sidecar host route and preserves the generic package Attempt contract.",
        ),
        _module(
            "test_resource_structure_integration.py",
            "semantic",
            ("B01", "B05", "B09", "B12", "B14A"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "The authenticated Resource MODULE port exposes only its non-terminal structure package and exact durable host binding.",
        ),
        _module(
            "test_reconfiguration_coordinator.py",
            "recovery",
            ("B02", "B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "One stable management facade orders zero-active retirement, catalog CAS, exact runtime rebuild, and durable replay.",
        ),
        _module(
            "test_mixed_tool_runtime.py",
            "durable",
            ("B07", "B09", "B12"),
            _ROOT,
            _TMP_ROOT,
            "Workbench and package tools share artifact, budget, result, and disclosure closure.",
        ),
        _module(
            "test_ocr_tool_adapter.py",
            "durable",
            ("B03", "B09"),
            _ROOT,
            _TMP_ROOT,
            "PP-OCR uses the common B09 source fence, Task-owned materialization, managed bundle, and typed dispatch settlement.",
        ),
        _module(
            "test_name_catalog.py",
            "semantic",
            ("B02",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Constellation and celestial bilingual catalog validation is deterministic.",
        ),
        _module(
            "test_planning.py",
            "recovery",
            ("B03", "B05"),
            _ROOT,
            _TMP_ROOT,
            "The singleton autonomous-loop sentinel preserves Step ownership across concurrency, replay, and fresh-store reopening.",
        ),
        _module(
            "test_production_host.py",
            "native_serial",
            ("B04", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Shipping host assembly publishes only standard ports after startup handoff and retires their kernel ownership on stop.",
        ),
        _module(
            "test_current_ocr.py",
            "native_serial",
            ("B04", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Real current OCR ports stage images through ordinary CHAT, reject empty or failed provider output, and isolate local OCR from LLM calls.",
        ),
        _module(
            "test_current_management.py",
            "native_serial",
            ("B04", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Real current hosts preserve task responsibility while provider and web management rebuild only after retirement.",
        ),
        _module(
            "test_sidecar_runtime.py",
            "recovery",
            ("B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Authenticated stdio requests reach only fixed V2 Task and Control ports, which are withdrawn before zero-active host retirement.",
        ),
        _module(
            "test_unconfigured_sidecar.py",
            "recovery",
            ("B02", "B03", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Unconfigured Control/OCR ownership, pre-admission rejection, single activation, and precise official model retirement.",
        ),
        _module(
            "test_interactive_shared_runtime.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Interactive authority and durable ordered history over the shared provider, scheduler, and attempt owner.",
        ),
        _module(
            "test_interactive_budget_recovery.py",
            "recovery",
            ("B02", "B04", "B06", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Cooperative scan cancellation within bounded settlement headroom, same-turn continuation and fuse isolation.",
        ),
        _module(
            "test_interactive_queue_promotion.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Atomic promotion of an exact queued entry into one live turn, with receipt and restart recovery.",
        ),
        _module(
            "test_native_schedule_dispatch.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Native Conversation polling, live effect authority, exact outcome reconciliation and no replay.",
        ),
        _module(
            "test_conversation_gpt_image.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Exact human approval, private Furnace image readback and scoped native attachment publication without replay.",
        ),
        _module(
            "test_interactive_agent_context.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Authorized agent metadata is bounded, current, and never appended as user history.",
        ),
        _module(
            "test_project_usage.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Project usage aggregates authorized physical facts and retains only counts during source deletion.",
        ),
        _module(
            "test_interactive_context.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Route-scoped context bounds, material accounting and append-only checkpoint reconstruction.",
        ),
        _module(
            "test_interactive_tool_loop.py",
            "semantic",
            ("B02",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Repeated tools are identified by exact capability, typed arguments and unchanged results.",
        ),
        _module(
            "test_tool_replay.py",
            "semantic",
            ("B02",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Wire-only references require the same visible source, complete text and matching revision.",
        ),
        _module(
            "test_interactive_codex_ledger.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Interactive wire facts, typed item identity, and fail-closed queue recovery without reexecution.",
        ),
        _module(
            "test_plugin_extension_runtime.py",
            "recovery",
            ("B02", "B03", "B07", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Extension pages preserve legacy data identity and enforce live actor and dependency requirements.",
        ),
        _module(
            "test_plugin_upgrade.py",
            "recovery",
            ("B02", "B03", "B07", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Exact local upgrade approval and one catalog switch preserve old data across failed and unknown commits.",
        ),
        _module(
            "test_plugin_extension_manifest.py",
            "durable",
            ("B03", "B07", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Bounded plugin extension declarations preserve legacy bytes and cannot bypass owner admission.",
        ),
        _module(
            "test_plugin_manifest.py",
            "durable",
            ("B03", "B07", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Native plugin material is bounded, immutable after capture, untrusted, and cannot escape its selected package.",
        ),
        _module(
            "test_interactive_plugin_pages.py",
            "recovery",
            ("B02", "B03", "B07", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Declarative plugin pages isolate installation data and recheck the actor and conversation ACL at every request.",
        ),
        _module(
            "test_conversation_plugin.py",
            "recovery",
            ("B02", "B03", "B07", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Selected local plugin contributions and Skill documents reach only their authorized interactive turn.",
        ),
        _module(
            "test_plugin_mcp_transport.py",
            "recovery",
            ("B03", "B07", "B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Pinned SDK stdio and HTTP use exact routes, bounded inputs, no ambient credentials and no tool replay.",
        ),
        _module(
            "test_plugin_mcp_owner.py",
            "recovery",
            ("B02", "B03", "B07", "B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Local approvals, per-conversation descriptor isolation, real SDK calls and durable MCP attempt fences.",
        ),
        _module(
            "test_approval_review.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Dedicated approval uses a bound single provider decision, preserves settings replay, and cannot replace human approval.",
        ),
        _module(
            "test_local_approval_cpu.py",
            "native_serial",
            ("B02", "B04", "B14A"),
            _SERIAL,
            _TMP_ROOT,
            "Opt-in pinned CPU approval uses the production review lane, original human fallback proof and confirmed process cleanup.",
        ),
        _module(
            "test_interactive_approval_denials.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Human denial reuses only the same live action proof; expiry and queued input keep their own boundaries.",
        ),
        _module(
            "test_interactive_approval_feedback.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "An approval note reaches the live model first; exactly one matching action may consume the original proof.",
        ),
        _module(
            "test_interactive_approval_selection.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Approval selection preserves admitted effects and is applied by exact new input at a sampling boundary.",
        ),
        _module(
            "test_conversation_sibling_tool.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Interactive-only catalog effects preserve user approval, owner ceilings, and unknown-result fencing.",
        ),
        _module(
            "test_conversation_agent_tool.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Persistent interactive agents reuse the shared scheduler, budget, and provider under live conversation authority.",
        ),
        _module(
            "test_child_model_notes.py",
            "recovery",
            ("B02", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Private desktop model notes survive temporary outages and reach only authorized root conversation prompts.",
        ),
        _module(
            "test_management_error_reporting.py",
            "recovery",
            ("B02", "B03", "B04", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Management failures preserve typed safe reasons, bounded diagnostics, and durable save and rejection truth.",
        ),
        _module(
            "test_managed_input_transport.py",
            "semantic",
            ("B04", "B14A"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "The Beichen input resolver adds trusted execution bindings without exposing host paths to task input.",
        ),
        _module(
            "test_progress.py",
            "semantic",
            ("B05", "B06"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Progress assessment and continuation policy are deterministic projections.",
        ),
        _module(
            "test_provider_routes.py",
            "semantic",
            ("B02", "B03"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Managed route snapshots are secret-free, digest-bound, and materialize only their selected physical channel.",
        ),
        _module(
            "test_provider_media.py",
            "recovery",
            ("B03", "B07"),
            _ROOT,
            _TMP_ROOT,
            "Trusted media inputs are frozen into stable provider handles and released only by Task ownership.",
        ),
        _module(
            "test_furnace_vision_receipts.py",
            "semantic",
            ("B03", "B05", "B06"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Private interactive transfers accept only physical measurements for the staged image and its bound vision route.",
        ),
        _module(
            "test_provider_runtime.py",
            "recovery",
            ("B03", "B05", "B06"),
            _ROOT,
            _TMP_ROOT,
            "Provider claim, physical start, durable result, response loss, and unknown outcome windows.",
        ),
        _module(
            "test_provider_idle_maintenance.py",
            "recovery",
            ("B05", "B06"),
            _ROOT,
            _TMP_ROOT,
            "Long provider waits checkpoint at cadence and at terminal/cancellation boundaries.",
        ),
        _module(
            "test_scheduler.py",
            "recovery",
            ("B03", "B04"),
            _ROOT,
            _TMP_ROOT,
            "FIFO/round-robin cursor, lease commit, and no-duplicate dispatch survive restart.",
        ),
        _module(
            "test_steps.py",
            "recovery",
            ("B03", "B05", "B06", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Prepared steps, reservations, provider/tool attempts, takeover, and closure replay exactly.",
        ),
        _module(
            "test_store_recovery.py",
            "native_serial",
            ("B03",),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Recovery includes Windows junction/reparse and directory-handle race contracts.",
        ),
        _module(
            "test_standard_port_contracts.py",
            "semantic",
            ("B14A",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Browser-neutral Task/Control wire contracts reject external authority and expose bounded views.",
        ),
        _module(
            "test_standard_port_runtime.py",
            "native_serial",
            ("B14A",),
            _SERIAL,
            _PROCESS_GLOBAL,
            "One short-lived production kernel proves standard submit/get/list/cancel and read-only Control routing without external effects.",
        ),
        _module(
            "test_task_observation.py",
            "durable",
            ("B14A",),
            _ROOT,
            _TMP_ROOT,
            "Current-root read-only observation preserves ordinary task scope, canonical final deduplication and bounded disclosure.",
        ),
        _module(
            "test_timing_stack_profile.py",
            "native_serial",
            ("B03", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Opt-in stack capture bounds first-party frames and correlates only the same writer lock.",
        ),
        _module(
            "test_out_of_band_diagnostics.py",
            "native_serial",
            ("B14A",),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Opt-in out-of-band progress remains bounded, content-free, atomic and nonblocking when its writer stalls.",
        ),
        _module(
            "test_worker_failure_diagnostics.py",
            "semantic",
            ("B14A",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Worker failure coordinates are bounded, content-free, ephemeral and fail-open.",
        ),
        _module(
            "test_transcript.py",
            "recovery",
            ("B03", "B04", "B05", "B07", "B08", "B09", "B14A"),
            _ROOT,
            _TMP_ROOT,
            "Read-only transcript paging preserves retained event order, scoped cursors, bounded safe projections, and cleaned-history truth.",
        ),
        _module(
            "test_terminal_retirement_boundaries.py",
            "native_serial",
            ("B08", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Terminal retirement atomically withdraws both retained runtime roles and terminal-only cache without waiting for TTL.",
        ),
        _module(
            "test_terminal_retirement_web.py",
            "native_serial",
            ("B08", "B09", "B12", "B14A"),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Published web claims retire only after FinalLedger cleanup and remain owned when a live Task blocks terminal retirement.",
        ),
        _module(
            "test_store.py",
            "native_serial",
            ("B03",),
            _SERIAL,
            _PROCESS_GLOBAL,
            "Immutable ledgers, transactions, native locks, path pinning, and replacement races.",
        ),
        _module(
            "test_ledger_transaction_validation.py",
            "semantic",
            ("B03",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Single-pass transaction serialization preserves canonical bytes, independent digests, shape checks, and deep immutability.",
        ),
        _module(
            "test_prepared_commit_materials.py", "semantic", ("B03",), _SEMANTIC, _NO_SHARED_STATE,
            "Prepared events and transactions preserve cold validation and encode each commit material once.",
        ),
        _module(
            "test_owned_json_encoding.py", "semantic", ("B01", "B03"), _SEMANTIC, _NO_SHARED_STATE,
            "Owned immutable JSON avoids repeat conversion while preserving strict cold input and payload digest semantics.",
        ),
        _module(
            "test_budget_lifecycle_typed_handoffs.py", "recovery", ("B04", "B05", "B06"), _ROOT, _TMP_ROOT,
            "Typed budget proof and lifecycle handoffs preserve exact authority, generated digests and cold recovery.",
        ),
        _module(
            "test_prompt_proposal_ownership.py", "recovery", ("B05", "B07"), _ROOT, _TMP_ROOT,
            "Prompt history and provider proposals retain accepted ownership with exact managed input binding.",
        ),
        _module(
            "test_conversion_owners.py", "native_serial", ("B03", "B07", "B09"), _SERIAL, _PROCESS_GLOBAL,
            "Artifact and disclosure ownership preserve cold validation and bounded current cache lifetimes.",
        ),
        _module(
            "test_integrated_store_state.py", "native_serial", ("B03", "B04"), _SERIAL, _PROCESS_GLOBAL,
            "Committed source indexes, typed deltas, incremental relationships and publication ownership stay coherent.",
        ),
        _module(
            "test_domain_artifact_acceptance.py", "semantic", ("B03", "B05", "B06", "B09"), _SEMANTIC, _NO_SHARED_STATE,
            "Domain and artifact consumers share accepted facts without weakening cold or dynamic bindings.",
        ),
        _module(
            "test_stable_autonomous_plan.py", "native_serial", ("B03", "B05", "B06"), _SERIAL, _PROCESS_GLOBAL,
            "Stable business plans retain unique turn authority, grant identity and cold closure replay.",
        ),
        _module(
            "test_accepted_prompt_context.py", "native_serial", ("B03", "B05", "B07"), _SERIAL, _PROCESS_GLOBAL,
            "Accepted prompt and history reuse preserve cold validation, cache lifetime and threshold compaction.",
        ),
        _module(
            "test_proposal_persistence.py", "semantic", ("B03", "B05"), _SEMANTIC, _NO_SHARED_STATE,
            "Compact model proposals preserve exact prior source and legacy cold decoding.",
        ),
        _module(
            "test_live_store_state.py", "native_serial", ("B03",), _SERIAL, _PROCESS_GLOBAL,
            "Shared pinned-directory I/O normalizes requested paths and releases handle-bound identity state.",
        ),
        _module(
            "test_incremental_live_projections.py", "semantic", ("B03", "B05"), _SEMANTIC, _NO_SHARED_STATE,
            "Accepted prefixes advance once; old or failed projections never replace current state.",
        ),
        _module(
            "test_runtime_append_state.py", "semantic", ("B03", "B08"), _SEMANTIC, _NO_SHARED_STATE,
            "Runtime append uses one accepted prefix and publishes memory only after durable success.",
        ),
        _module(
            "test_owned_runtime_material.py", "semantic", ("B03", "B08"), _SEMANTIC, _NO_SHARED_STATE,
            "Runtime receipts encode once and Child identity ownership follows assignment, generation and retirement.",
        ),
        _module(
            "test_command_commit_fact.py", "durable", ("B03", "B04"), _ROOT, _TMP_ROOT,
            "Unified lifecycle command facts preserve legacy state, exact times, lease semantics and canonical transaction bytes.",
        ),
        _module(
            "test_startup_downstream_quarantine.py", "recovery", ("B03", "B04", "B08", "B09"), _ROOT, _TMP_ROOT,
            "One-shot startup isolates exact unresolved old-task obligations without granting recovery work or accepting foreign authority.",
        ),
        _module(
            "test_startup_name_retirement.py", "recovery", ("B03", "B04", "B08"), _ROOT, _TMP_ROOT,
            "Restart retires old name occupancy without releasing identity, history or unresolved responsibility.",
        ),
        _module(
            "test_step_result_phase.py", "durable", ("B03", "B05", "B06"), _ROOT, _TMP_ROOT,
            "Result phases settle and close atomically, preserve accounting on local close failure and reconcile unknown publication.",
        ),
        _module(
            "test_step_preparation_phase.py", "durable", ("B03", "B05", "B06", "B07"), _ROOT, _TMP_ROOT,
            "Preparation publishes one grant-bound Step phase and resolves its real predecessor without intermediate commit hashes.",
        ),
        _module(
            "test_unified_state_mechanism.py", "semantic", ("B03", "B04"), _SEMANTIC, _NO_SHARED_STATE,
            "Lifecycle deltas preserve legacy state and accepted prefixes do not replay old facts.",
        ),
        _module(
            "test_live_child_maintenance.py", "semantic", ("B08",), _SEMANTIC, _NO_SHARED_STATE,
            "Ordinary child maintenance touches active work and unfinished postcommit obligations only.",
        ),
        _module(
            "test_title_policy.py",
            "semantic",
            ("B02",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Natural sentence title cleaning, redaction, and grapheme fallback are deterministic.",
        ),
        _module(
            "test_tool_projection_accounting.py",
            "recovery",
            ("B03", "B06", "B07", "B09"),
            _ROOT,
            _TMP_ROOT,
            "Tool-owned receipts and controller projections compose once, preserving unknown liabilities, durable replay, and historical measurement methods.",
        ),
        _module(
            "test_tool_runtime_loop.py",
            "durable",
            ("B05", "B07", "B09", "B12"),
            _ROOT,
            _TMP_ROOT,
            "Model proposals traverse disclosure, authority, budget, artifact, and tool-result closure.",
        ),
        _module(
            "test_w06_progressive_web_disclosure.py",
            "semantic",
            ("B05", "B09", "B12"),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Task-owned generic disclosure keeps the allowed web pair hidden until the Agent explicitly requests the registered web capability.",
        ),
        _module(
            "test_w06_plan_disclosure_integration.py",
            "durable",
            ("B05", "B09", "B12"),
            _ROOT,
            _TMP_ROOT,
            "Typed tool intent is validated against the frozen Task capability, committed durably, and reused for exact autonomous-loop disclosure.",
        ),
        _module(
            "test_web_management.py",
            "recovery",
            ("B02", "B12"),
            _ROOT,
            _TMP_ROOT,
            "One v2-control authority freezes web policy and exact credential generations, recovers interrupted legacy bootstrap, and keeps missing-key backends dormant.",
        ),
        _module(
            "test_unified_tools.py",
            "recovery",
            ("B03", "B07", "B09", "B12"),
            _ROOT,
            _TMP_ROOT,
            "Unified gateway crash/restart, protected effects, progressive direct-web execution, and artifact receipts.",
        ),
        _module(
            "test_verification_architecture.py",
            "semantic",
            ("G1",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "V0 self-tests enforce complete, fail-closed verification ownership metadata.",
            infrastructure=True,
        ),
        _module(
            "test_verification_settlement.py",
            "semantic",
            ("G1",),
            _SEMANTIC,
            _NO_SHARED_STATE,
            "Offline V0 evidence settlement self-tests do not execute product behavior.",
            infrastructure=True,
        ),
    )
}


def _invariant(
    invariant_id: str,
    batch: str,
    mechanism: str,
    authority_nodeid: str,
) -> CoreInvariant:
    return CoreInvariant(
        invariant_id=invariant_id,
        batch=batch,
        mechanism=mechanism,
        authority_nodeids=(authority_nodeid,),
    )


CORE_INVARIANTS: Final[dict[str, CoreInvariant]] = {
    item.invariant_id: item
    for item in (
        _invariant(
            "b01_external_task_control_exclusion",
            "B01",
            "External Task submission cannot inject runtime routing or identity authority.",
            "tests/yichen_llm_workbench/v2/test_contracts.py::test_external_task_submit_rejects_runtime_and_identity_control[channel_id-channel-1]",
        ),
        _invariant(
            "b01_frozen_task_registry_snapshot",
            "B01",
            "Admission replay uses the originally frozen resolver and registry snapshot.",
            "tests/yichen_llm_workbench/v2/test_admission.py::test_task_port_resolver_snapshot_is_frozen_on_replay",
        ),
        CoreInvariant(
            invariant_id="b02_config_migration_idempotence",
            batch="B02",
            mechanism="Managed config migration and revision writes are idempotent single-writer facts.",
            authority_nodeids=(
                "tests/yichen_llm_workbench/v2/test_config_credentials.py::test_completed_migration_is_byte_idempotent",
                "tests/yichen_llm_workbench/v2/test_config_models.py::test_same_expected_revision_has_exactly_one_writer",
            ),
        ),
        _invariant(
            "b02_managed_name_reservation_authority",
            "B02",
            "Managed names reject unknown, duplicate and disabled reservations.",
            "tests/yichen_llm_workbench/v2/test_name_catalog.py::test_unknown_duplicate_or_disabled_reservations_fail_closed",
        ),
        _invariant(
            "b03_immutable_transaction_recovery",
            "B03",
            "Transaction recovery pins one canonical ledger identity across validation reads.",
            "tests/yichen_llm_workbench/v2/test_store.py::test_transaction_recovery_pins_shared_ledger_root_across_file_reads",
        ),
        _invariant(
            "b04_admission_crash_single_mapping",
            "B04",
            "A crash after admission intent recovers one canonical task mapping.",
            "tests/yichen_llm_workbench/v2/test_admission.py::test_each_admission_crash_point_recovers_one_canonical_mapping[after_intent_commit]",
        ),
        _invariant(
            "b04_scheduler_lease_no_duplicate_dispatch",
            "B04",
            "Lease-commit recovery cannot dispatch the same MainAgent twice.",
            "tests/yichen_llm_workbench/v2/test_scheduler.py::test_crash_after_lease_commit_recovery_does_not_dispatch_duplicate",
        ),
        CoreInvariant(
            invariant_id="b04_finalledger_before_cleanup",
            batch="B04",
            mechanism=(
                "FinalLedger publication preserves its artifact and precedes "
                "independent auxiliary cleanup."
            ),
            authority_nodeids=(
                "tests/yichen_llm_workbench/v2/test_final_records.py::test_final_record_commits_before_independent_cleanup_and_preserves_artifact",
            ),
        ),
        _invariant(
            "b05_autonomous_singleton_plan_fence",
            "B05",
            "Durable plan commits reject any controller-owned multi-stage successor.",
            "tests/yichen_llm_workbench/v2/test_planning.py::test_plan_commit_rejects_a_non_singleton_successor",
        ),
        _invariant(
            "b06_unknown_outcome_real_cost_reconciliation",
            "B06",
            "No-effect failure and unknown outcome settle real cost and retain reconciliation.",
            "tests/yichen_llm_workbench/v2/test_budget.py::test_no_effect_failure_and_outcome_unknown_settle_real_cost_and_reconcile",
        ),
        _invariant(
            "b07_artifact_first_crash_recovery",
            "B07",
            "Canonical artifact commit recovers projections without cross-task authority.",
            "tests/yichen_llm_workbench/v2/test_artifacts.py::test_crash_windows_recover_idempotently_without_cross_execution_authority[artifact_committed]",
        ),
        CoreInvariant(
            invariant_id="b07_rolling_note_checkpoint_restart",
            batch="B07",
            mechanism=(
                "A committed model-written rolling note and its exact transport-release "
                "obligation restart idempotently without resubmitting the model request."
            ),
            authority_nodeids=(
                "tests/yichen_llm_workbench/v2/test_compaction.py::test_checkpoint_crash_windows_restart_idempotently[after_checkpoint_commit]",
                "tests/yichen_llm_workbench/v2/test_composition.py::test_persisted_compaction_release_obligation_retries_without_resubmission",
            ),
        ),
        CoreInvariant(
            invariant_id="b08_child_durable_release_and_delivery",
            batch="B08",
            mechanism=(
                "A Child terminal is durable before transport consumption; verified physical "
                "release precedes result publication, and name release plus parent notification "
                "follow the durable result."
            ),
            authority_nodeids=(
                "tests/yichen_llm_workbench/v2/test_child_runtime_production.py::test_child_release_failure_retries_before_publishing_released_result",
                "tests/yichen_llm_workbench/v2/test_child_delivery_recovery.py::test_recover_execution_sagas_closes_completion_postcommit_windows[after_result_commit_before_name_release]",
            ),
        ),
        _invariant(
            "b08_child_physical_start_lease_fence",
            "B08",
            "Lease renewal remains fenced until Child physical start is durably published.",
            "tests/yichen_llm_workbench/v2/test_child_runtime_production.py::test_physical_start_fence_blocks_lease_renew_until_p_is_durable",
        ),
        _invariant(
            "b09_authorization_first_single_execution",
            "B09",
            "Authorization-first crash replay executes one backend attempt and preserves its artifact.",
            "tests/yichen_llm_workbench/v2/test_unified_tools.py::test_authorization_first_crash_replay_executes_once_and_keeps_large_success",
        ),
        _invariant(
            "b09_outcome_unknown_attempt_reconciliation",
            "B09",
            "Unknown tool outcome retains responsibility and reconciles the same attempt.",
            "tests/yichen_llm_workbench/v2/test_unified_tools.py::test_outcome_unknown_retains_responsibility_and_reconciles_same_attempt",
        ),
        _invariant(
            "b12_managed_web_policy_freeze",
            "B12",
            "Managed policy replacement is revisioned and preserves previously frozen snapshots.",
            "tests/yichen_llm_workbench/v2/test_web_management.py::test_policy_replacement_is_revisioned_and_old_snapshot_remains_frozen",
        ),
        _invariant(
            "b14a_standard_port_scope_and_projection",
            "B14A",
            "The standard Task/Control surface enters the unique kernel, preserves caller scope, and returns only bounded projections.",
            "tests/yichen_llm_workbench/v2/test_standard_port_runtime.py::test_standard_ports_call_unique_kernel_without_external_effects",
        ),
        CoreInvariant(
            invariant_id="b14a_finalledger_terminal_report_delivery",
            batch="B14A",
            mechanism="A terminal report is a deterministic FinalLedger projection; only a durable accepted or dropped receipt permits retention.",
            authority_nodeids=(
                "tests/yichen_llm_workbench/v2/test_terminal_reports.py::test_ack_retry_after_atomic_replace_response_loss_is_idempotent",
                "tests/yichen_llm_workbench/v2/test_terminal_reports.py::test_pending_blocks_weekly_prune_and_settled_report_allows_delete",
            ),
        ),
    )
}


RISK_TO_INVARIANTS: Final[dict[str, tuple[str, ...]]] = {
    risk: tuple(
        invariant.invariant_id
        for invariant in CORE_INVARIANTS.values()
        if invariant.batch == risk
    )
    for risk in RISK_AREAS
    if risk != "G1"
}

AUTHORITY_NODE_TO_INVARIANT: Final[dict[str, str]] = {
    nodeid: invariant.invariant_id
    for invariant in CORE_INVARIANTS.values()
    for nodeid in invariant.authority_nodeids
}


NODE_LAYER_OVERRIDES: Final[dict[str, NodeLayerOverride]] = {
    item.nodeid: item
    for item in (
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_main_agent.py::test_prompt_allowlist_ignores_ui_identity_and_rejects_extra_fields",
            effective_layer="semantic",
            rationale="Validated prompt DTO policy has no durable store or recovery dependency.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_main_agent.py::test_model_safe_plan_references_all_repeated_canonical_text_once",
            effective_layer="semantic",
            rationale="Canonical prompt reference projection is deterministic DTO semantics.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_main_agent.py::test_main_name_matching_orion_business_text_is_not_identity_leak",
            effective_layer="semantic",
            rationale="Identity-leak allowlist evaluation is deterministic DTO semantics.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_compaction.py::test_effective_target_uses_only_the_selected_workbench_width",
            effective_layer="semantic",
            rationale="The selected Workbench width is the deterministic compaction boundary.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_compaction.py::test_provider_neutral_context_estimator_is_versioned_and_not_bytes_equal_tokens",
            effective_layer="semantic",
            rationale="The provider-neutral UTF-8 estimate is deterministic and store independent.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_config_models.py::test_v2_defaults_are_adjustable_defaults_not_fixed_tool_limits",
            effective_layer="semantic",
            rationale="Default model configuration validation does not open the revisioned store.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_config_models.py::test_legacy_settings_read_projects_routes_and_drops_tool_counter",
            effective_layer="semantic",
            rationale="Legacy settings projection is a pure DTO conversion without writer state.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_config_models.py::test_logical_model_projection_never_exposes_private_route",
            effective_layer="semantic",
            rationale="Public logical-model projection is deterministic redaction semantics.",
        ),
        NodeLayerOverride(
            nodeid="tests/yichen_llm_workbench/v2/test_config_models.py::test_private_model_route_accepts_only_workbench_channel_credentials",
            effective_layer="semantic",
            rationale="Private route DTO validation has no filesystem or concurrency dependency.",
        ),
    )
}


CHARACTERIZATION_MODULES: Final[frozenset[str]] = frozenset(
    {
        "test_name_catalog.py",
        "test_progress.py",
        "test_title_policy.py",
    }
)


EXTERNAL_G1_EVIDENCE: Final[tuple[ExternalG1Evidence, ...]] = (
    ExternalG1Evidence(
        "g1_contracts_generate",
        "npm run contracts:generate",
        "generated_contracts",
    ),
    ExternalG1Evidence(
        "g1_contracts_check",
        "npm run contracts:check",
        "generated_contracts",
    ),
    ExternalG1Evidence(
        "g1_rust_contracts",
        "cargo test -p yichen-contracts --locked",
        "rust_contracts",
    ),
    ExternalG1Evidence(
        "g1_whole_workbench_python",
        "python -m pytest tests/yichen_llm_workbench",
        "whole_workbench_python",
    ),
    ExternalG1Evidence(
        "g1_sidecar_build",
        "npm run llm-workbench-sidecar:build",
        "sidecar_package",
    ),
    ExternalG1Evidence(
        "g1_sidecar_verify",
        "npm run llm-workbench-sidecar:verify",
        "sidecar_package",
    ),
)


def module_invariant_ids(entry: ModuleVerification) -> tuple[str, ...]:
    invariant_ids: list[str] = []
    for risk in entry.risk_areas:
        for invariant_id in RISK_TO_INVARIANTS.get(risk, ()):
            if invariant_id not in invariant_ids:
                invariant_ids.append(invariant_id)
    return tuple(invariant_ids)


def default_matrix_role(entry: ModuleVerification) -> MatrixRole:
    if entry.module_file in CHARACTERIZATION_MODULES:
        return "characterization"
    return "complementary"


def effective_layer(nodeid: str, entry: ModuleVerification) -> VerificationLayer:
    override = NODE_LAYER_OVERRIDES.get(nodeid)
    return override.effective_layer if override is not None else entry.primary_layer


class UnknownV2TestModuleError(LookupError):
    pass


def require_module_verification(module_file: str) -> ModuleVerification:
    try:
        return MODULE_VERIFICATION[module_file]
    except KeyError as exc:
        raise UnknownV2TestModuleError(
            f"unclassified Workbench v2 test module: {module_file}"
        ) from exc


def validate_verification_catalog() -> tuple[str, ...]:
    issues: list[str] = []
    entries = tuple(MODULE_VERIFICATION.values())
    for key, entry in MODULE_VERIFICATION.items():
        if key != entry.module_file:
            issues.append(f"catalog key mismatch: {key} != {entry.module_file}")
        if entry.primary_layer not in VERIFICATION_LAYERS:
            issues.append(f"unsupported layer for {key}: {entry.primary_layer}")
        unknown_risks = set(entry.risk_areas).difference(RISK_AREAS)
        if unknown_risks:
            issues.append(f"unsupported risk areas for {key}: {sorted(unknown_risks)}")
        if "G1" not in entry.risk_areas:
            issues.append(f"G1 ownership missing for {key}")
        if entry.concurrency not in CONCURRENCY_POLICIES:
            issues.append(f"unsupported concurrency policy for {key}: {entry.concurrency}")
        if entry.primary_layer == "native_serial" and entry.concurrency != _SERIAL:
            issues.append(f"native_serial module is not serial: {key}")
        if entry.primary_layer != "native_serial" and entry.concurrency == _SERIAL:
            issues.append(f"non-native module is unexpectedly process-global: {key}")
        if not entry.isolation:
            issues.append(f"isolation requirements missing for {key}")
        if not entry.rationale.strip():
            issues.append(f"rationale missing for {key}")
    product_coverage = {
        risk
        for entry in entries
        if not entry.infrastructure
        for risk in entry.risk_areas
    }
    missing_risks = set(RISK_AREAS).difference(product_coverage)
    if missing_risks:
        issues.append(f"product risk coverage missing: {sorted(missing_risks)}")
    authority_nodes = [
        nodeid
        for invariant in CORE_INVARIANTS.values()
        for nodeid in invariant.authority_nodeids
    ]
    if len(authority_nodes) != len(set(authority_nodes)):
        issues.append("authority nodeids must be globally unique")
    for key, invariant in CORE_INVARIANTS.items():
        if key != invariant.invariant_id:
            issues.append(f"invariant key mismatch: {key} != {invariant.invariant_id}")
        if invariant.batch not in RISK_TO_INVARIANTS:
            issues.append(f"unsupported invariant batch for {key}: {invariant.batch}")
        if not invariant.mechanism.strip():
            issues.append(f"invariant mechanism missing for {key}")
        if not invariant.authority_nodeids:
            issues.append(f"authority node missing for {key}")
        for nodeid in invariant.authority_nodeids:
            if "*" in nodeid or "?" in nodeid or "::" not in nodeid:
                issues.append(f"authority node must be exact for {key}: {nodeid}")
                continue
            module_file = nodeid.split("::", 1)[0].rsplit("/", 1)[-1]
            entry = MODULE_VERIFICATION.get(module_file)
            if entry is None or entry.infrastructure:
                issues.append(f"authority node has no product module for {key}: {nodeid}")
            elif invariant.batch not in entry.risk_areas:
                issues.append(
                    f"authority node module does not own {invariant.batch} for {key}"
                )
    for entry in entries:
        if not entry.infrastructure and not module_invariant_ids(entry):
            issues.append(f"product module has no invariant ownership: {entry.module_file}")
    for nodeid, override in NODE_LAYER_OVERRIDES.items():
        if nodeid != override.nodeid:
            issues.append(f"layer override key mismatch: {nodeid}")
        if "*" in nodeid or "?" in nodeid or "::" not in nodeid:
            issues.append(f"layer override must be exact: {nodeid}")
        module_file = nodeid.split("::", 1)[0].rsplit("/", 1)[-1]
        entry = MODULE_VERIFICATION.get(module_file)
        if entry is None or entry.infrastructure:
            issues.append(f"layer override has no product module: {nodeid}")
        elif entry.primary_layer == "semantic":
            issues.append(f"semantic module does not need a layer override: {nodeid}")
        if override.effective_layer != "semantic":
            issues.append(f"reviewed layer override must target semantic: {nodeid}")
        if not override.rationale.strip():
            issues.append(f"layer override rationale missing: {nodeid}")
    evidence_ids = {evidence.evidence_id for evidence in EXTERNAL_G1_EVIDENCE}
    if len(EXTERNAL_G1_EVIDENCE) != 6 or len(evidence_ids) != 6:
        issues.append("external G1 evidence must contain six unique gates")
    for evidence in EXTERNAL_G1_EVIDENCE:
        if evidence.v0_status != "reused_not_rerun_v0" or evidence.node_backed:
            issues.append(f"external G1 evidence status is inaccurate: {evidence.evidence_id}")
    return tuple(issues)


_CATALOG_ISSUES = validate_verification_catalog()
if _CATALOG_ISSUES:
    raise RuntimeError("; ".join(_CATALOG_ISSUES))
