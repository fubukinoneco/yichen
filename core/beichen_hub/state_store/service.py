from __future__ import annotations

import threading
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Any, Mapping

from ..bootstrap_contracts import BootstrapProgressSink
from ..contracts import OutboundIntent, ResponseDeliveryResult
from ..errors import HUB_STATE_DATABASE_FAILED
from ..information_control.repository import (
    SQLiteInformationControlRepository,
)
from ..information_control import LegacyInboundEventAdapter
from ..capabilities.disclosure_repository import CapabilityDisclosureRepository
from ..capabilities.disclosure_directory import CapabilityDirectoryStore
from ..logical_work_thread import LogicalWorkThreadService
from ..responsibility import ResponsibilityConfig, ResponsibilityConfigStore
from ..responsibility.service import ResponsibilityService
from ..run_repository import NATIVE_CONVERSATION_INTERRUPTED, NATIVE_CONVERSATION_RELOADED
from ..scheduling.repository import SQLiteScheduleRepository
from ..xingshi_graph.codec import PayloadCodec
from .agent_session_repository import SQLiteAgentSessionRepository
from ..agent_tasks import AgentTaskService
from ..agent_tasks.repository import SQLiteAgentTaskRepository
from .config import RuntimeStateConfig, RuntimeStateConfigStore
from .connector_ingress import SQLiteConnectorIngressRepository
from .database import create_runtime_state_database
from .formal_task_scheduling_repository import SQLiteFormalTaskSchedulingRepository
from .logical_work_thread_repository import SQLiteLogicalWorkThreadRepository
from .outbound import SQLiteOutboundIntentRepository
from .run_repository import SQLiteRunRepository
from .response_outbox import SQLiteResponseOutboxRepository
from .tool_execution_repository import SQLiteToolExecutionRepository

if TYPE_CHECKING:
    from ..sequence_protocol.caller_access import (
        CallerAccessFlags,
        CallerAccessTarget,
        SequenceCallerAccessStore,
    )


class RuntimeStateService:
    component_name = "runtime_state"

    def __init__(
        self,
        *,
        config: RuntimeStateConfig | None = None,
        config_dir: str | Path | None = None,
        responsibility_config: ResponsibilityConfig | None = None,
        responsibility_config_dir: str | Path | None = None,
        timezone_provider: Callable[[], str] | None = None,
    ) -> None:
        if config is not None and config_dir is not None:
            raise ValueError("config and config_dir cannot both be provided")
        if (
            responsibility_config is not None
            and responsibility_config_dir is not None
        ):
            raise ValueError(
                "responsibility_config and responsibility_config_dir cannot both be provided"
            )
        self.config = config or RuntimeStateConfigStore(config_dir).load()
        self.responsibility_config = (
            responsibility_config
            or ResponsibilityConfigStore(responsibility_config_dir).load()
        )
        self._database = create_runtime_state_database(self.config)
        codec = PayloadCodec(
            self.config.compression_threshold_bytes,
            corrupted_code=HUB_STATE_DATABASE_FAILED,
            corrupted_message="Stored Beichen runtime state is corrupted.",
        )
        self.information_control = SQLiteInformationControlRepository(
            self._database,
            codec,
        )
        self.information_adapter = LegacyInboundEventAdapter(
            timezone_provider=timezone_provider,
        )
        self.run_repository = SQLiteRunRepository(
            self._database,
            codec,
            crash_recovery_limit=self.responsibility_config.crash_loop_fuse_count,
            information_control=self.information_control,
            information_adapter=self.information_adapter,
        )
        self.agent_sessions = SQLiteAgentSessionRepository(
            self._database,
            codec,
        )
        self.tool_executions = SQLiteToolExecutionRepository(
            self._database,
            codec,
        )
        self.formal_task_scheduling = SQLiteFormalTaskSchedulingRepository(
            self._database,
        )
        self.capability_disclosures = CapabilityDisclosureRepository(
            self._database,
        )
        self.capability_directory = CapabilityDirectoryStore(self._database)
        self.schedules = SQLiteScheduleRepository(
            self._database,
            codec,
        )
        self.response_outbox = SQLiteResponseOutboxRepository(
            self._database,
            codec,
        )
        self.outbound_intents = SQLiteOutboundIntentRepository(
            self._database,
            codec,
        )
        self.connector_ingress = SQLiteConnectorIngressRepository(self._database)
        self.logical_work_thread_repository = SQLiteLogicalWorkThreadRepository(
            self._database,
        )
        self.logical_work_threads = LogicalWorkThreadService(
            self.logical_work_thread_repository,
        )
        self.agent_task_repository = SQLiteAgentTaskRepository(self._database)
        self.agent_tasks = AgentTaskService(
            self.agent_task_repository,
            self.logical_work_thread_repository,
        )
        self.responsibilities = ResponsibilityService(
            self._database,
            codec,
            self.responsibility_config,
        )
        self._lock = threading.RLock()
        self._started = False
        self._recovered_uncertain = 0
        self._recovered_outbound_uncertain: tuple[OutboundIntent, ...] = ()
        self._native_conversation_startup: tuple[str, str] | None = None

    def bind_native_conversation_reset_owner(self, owner_id: str) -> None:
        self.bind_native_conversation_startup_owner(owner_id, reload=True)

    def bind_native_conversation_startup_owner(self, owner_id: str, *, reload: bool = False) -> None:
        with self._lock:
            if (
                self._started
                or self._native_conversation_startup is not None
                or not isinstance(owner_id, str)
                or not owner_id
            ):
                raise ValueError("native conversation recovery must be bound before start")
            self._native_conversation_startup = (
                owner_id, NATIVE_CONVERSATION_RELOADED if reload else NATIVE_CONVERSATION_INTERRUPTED
            )

    def close_native_conversation(
        self, run_id: str, reason_code: str
    ) -> tuple[ResponseDeliveryResult, ...]:
        with self._database.transaction() as connection:
            self.run_repository.close_native_response_delivery_in_transaction(
                connection, run_id, reason_code=reason_code
            )
            return self.response_outbox.close_native_run_in_transaction(
                connection, run_id, reason_code=reason_code
            )

    def _close_native_conversations_before_recovery(self) -> None:
        binding = self._native_conversation_startup
        if binding is None:
            return
        owner_id, reason_code = binding
        with self._database.transaction() as connection:
            run_ids = self.run_repository.close_native_conversations_for_startup_in_transaction(
                connection, owner_id=owner_id, reason_code=reason_code
            )
            for run_id in run_ids:
                self.response_outbox.close_native_run_in_transaction(
                    connection, run_id, reason_code=reason_code
                )
        self._native_conversation_startup = None

    @property
    def recovered_outbound_uncertain(self) -> tuple[OutboundIntent, ...]:
        return self._recovered_outbound_uncertain

    def take_recovered_outbound_uncertain(self) -> tuple[OutboundIntent, ...]:
        with self._lock:
            recovered = self._recovered_outbound_uncertain
            self._recovered_outbound_uncertain = ()
        return recovered

    def replace_responsibility_config(
        self,
        config: ResponsibilityConfig,
    ) -> None:
        with self._lock:
            self.responsibilities.replace_config(config)
            self.run_repository.replace_crash_recovery_limit(
                config.crash_loop_fuse_count
            )
            self.responsibility_config = config

    def create_sequence_caller_access_store(
        self, *,
        resolve_defaults: Callable[
            [CallerAccessTarget], CallerAccessFlags | dict[str, Any] | None,
        ],
    ) -> SequenceCallerAccessStore:
        """Bind availability metadata to this runtime state's existing database."""
        from ..sequence_protocol.caller_access import SequenceCallerAccessStore

        return SequenceCallerAccessStore(self._database, resolve_defaults=resolve_defaults)

    def bind_bootstrap_progress(self, progress: BootstrapProgressSink) -> None:
        self._database.bind_startup_progress(
            lambda schema_name: progress.advance(
                "runtime_state.sqlite.progress",
                component=self.component_name,
                detail={"database": schema_name},
            )
        )

    def prepare_storage(self) -> None:
        """Open the original schema without recovering cognition work."""
        with self._lock:
            try:
                self._database.start()
            finally:
                self._database.end_startup_progress()

    def start(self) -> None:
        with self._lock:
            self.prepare_storage()
            try:
                self.start_cognition()
            except Exception:
                self._database.stop(checkpoint=False)
                raise

    def start_cognition(self) -> None:
        with self._lock:
            if self._started:
                return
            if not self._database.started:
                raise RuntimeError("runtime state storage must be prepared before cognition recovery")
            self._close_native_conversations_before_recovery()
            self.agent_sessions.clear_stale_leases()
            self.logical_work_threads.recover_after_crash()
            self._recovered_outbound_uncertain = self.outbound_intents.recover_incomplete()
            self._recovered_uncertain = self.tool_executions.recover_incomplete()
            self.responsibilities.start()
            self._started = True

    def stop_cognition(self) -> None:
        with self._lock:
            if not self._started:
                return
            self.responsibilities.stop()
            self._started = False

    def stop(self) -> None:
        with self._lock:
            self.stop_cognition()
            self._database.stop()

    def health(self) -> Mapping[str, Any]:
        values = self._database.health(
            table_counts=(
                "runs",
                "inbound_events",
                "run_recovery_quarantine",
                "agent_sessions",
                "tool_executions",
                "capability_definition_receipts",
                "capability_invocation_grants",
                "scheduled_tasks",
                "schedule_occurrences",
                "response_outbox",
                "information_records",
                "experience_boundaries",
                "outbound_intents",
                "connector_ingress_spool",
                "logical_work_threads",
                "logical_work_thread_runs",
                "logical_work_thread_terminal_proofs",
                "logical_work_thread_terminal_authorizations",
                "logical_work_thread_child_work",
                "logical_work_thread_outbox",
                "agent_tasks",
                "responsibilities",
                "responsibility_revisions",
                "responsibility_goals",
                "responsibility_checkpoints",
                "responsibility_commands",
                "responsibility_conflicts",
                "responsibility_waits",
                "responsibility_wait_closures",
                "responsibility_run_links",
                "responsibility_run_closures",
                "responsibility_budget_accounts",
                "responsibility_budget_grants",
                "responsibility_budget_reservations",
                "responsibility_budget_ledger",
                "responsibility_budget_renewals",
                "responsibility_budget_adoptions",
                "responsibility_migration_candidates",
            )
        )
        return {
            **values,
            "status": (
                values["status"] if self._started else "stopped"
            ),
            "recovered_uncertain_executions": self._recovered_uncertain,
            "responsibility": self.responsibilities.health().model_dump(
                mode="json"
            ),
            "logical_work_threads": self.logical_work_threads.health(),
        }

    def checkpoint(self, *, truncate: bool = False) -> dict[str, Any]:
        return self._database.checkpoint(truncate=truncate)
