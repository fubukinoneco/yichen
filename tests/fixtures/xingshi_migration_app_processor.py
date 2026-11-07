"""Deterministic model replacement using the original task and tool owners."""
from __future__ import annotations

from core.beichen_hub import RunDirective, RunDirectiveKind, ToolCallItem, ToolExecutionContext, ToolExecutionStatus, work_mode_scope_key
from core.beichen_hub.capabilities.execution_evidence import ToolExecutionCallerBinding, ToolExecutionOriginKind
from core.beichen_hub.contracts import ModelInvocationBinding, new_invocation_id, utc_now
from core.beichen_hub.xingshi_migration.request import trusted_migration_request
from core.beichen_hub.xingshi_migration.capabilities import XingshiMigrationCapabilityProvider
from jsonschema import Draft202012Validator


FIXTURE_GUIDE = (
    "Synthetic isolated migration. The original M01 journal and the native-listed custom PostgreSQL table "
    "are independent read-only captures, not an atomic cross-store snapshot. Preserve custom fields. "
    "Native core confirmation alone may replace target memory; source remains live. "
    "No external provider or channel credentials are included."
)


def capture_arguments(source_id: str, revision: int) -> dict:
    return {"source_id": source_id, "expected_revision": revision}


def read_arguments(material_id: str, maximum_bytes: int) -> dict:
    return {"material_id": material_id, "offset": 0, "maximum_bytes": maximum_bytes}


def guide_arguments(revision: int) -> dict:
    return {"text": FIXTURE_GUIDE, "expected_revision": revision}


def seal_arguments(revision: int) -> dict:
    return {"expected_revision": revision}


def prepare_arguments(material_id: str, revision: int) -> dict:
    return {"material_id": material_id, "expected_revision": revision}


def preflight_arguments() -> None:
    class NoHostCalls:
        def request(self, *_args, **_kwargs):
            raise AssertionError("pure fixture preflight must not request native authority")

    definitions = {item.definition.llm_name: item.definition
                   for item in XingshiMigrationCapabilityProvider(NoHostCalls()).load()}
    samples = (
        ("xingshi_migration_sources", {}),
        ("xingshi_migration_capture", capture_arguments("1" * 64, 1)),
        ("xingshi_migration_read", read_arguments("2" * 64, 65_536)),
        ("xingshi_migration_read", read_arguments("2" * 64, 64)),
        ("xingshi_migration_guide", guide_arguments(3)),
        ("xingshi_migration_seal", seal_arguments(4)),
        ("xingshi_migration_prepare_memory", prepare_arguments("2" * 64, 1)),
    )
    for name, arguments in samples:
        Draft202012Validator(definitions[name].input_schema).validate(arguments)
        ToolCallItem(tool_name=name, arguments=arguments, provider_call_id="synthetic-parser-only")


class MigrationProcessor:
    def __init__(self, runtime) -> None:
        self.runtime = runtime
        self.results: dict[str, dict] = {}

    def process(self, context):
        request = trusted_migration_request(context.root_event)
        if request is None:
            return RunDirective(kind=RunDirectiveKind.COMPLETE)
        try:
            result = self._export(context) if request.kind == "export" else self._import(context)
            self.results[request.operation_id] = {"run_id": str(context.run_state.run_id), "result": result}
            return RunDirective(kind=RunDirectiveKind.COMPLETE)
        except Exception as error:
            self.results[request.operation_id] = {
                "run_id": str(context.run_state.run_id), "error": getattr(error, "code", type(error).__name__),
                "diagnostic": str(error)[:1024],
            }
            raise

    def _tool(self, run, name: str, arguments: dict) -> dict:
        progress = self.runtime.tool_progress
        try:
            progress.record(name, "definition_freeze_begin", cancelled=run.is_cancelled())
            description = self._freeze(run)
            progress.record(name, "definition_freeze_end", cancelled=run.is_cancelled())
            progress.record(name, "describe_begin", cancelled=run.is_cancelled())
            self._execute_frozen(run, description, "beichen_describe_capability", {"name": name})
            progress.record(name, "describe_end", cancelled=run.is_cancelled())
            progress.record(name, "invocation_freeze_begin", cancelled=run.is_cancelled())
            invocation = self._freeze(run)
            progress.record(name, "invocation_freeze_end", cancelled=run.is_cancelled())
            progress.record(name, "execute_begin", cancelled=run.is_cancelled())
            result = self._execute_frozen(run, invocation, name, arguments)
            progress.record(name, "execute_end", cancelled=run.is_cancelled())
            return result
        except Exception as error:
            progress.record(name, "tool_failed", cancelled=run.is_cancelled(), error=error)
            raise

    def _freeze(self, run):
        return self.runtime.prompt_manager.freeze(
            root_event=run.root_event, trigger_event=run.root_event, run_id=run.run_state.run_id,
            invocation_id=new_invocation_id(), logical_work_thread=run.logical_work_thread,
            model_binding=ModelInvocationBinding(
                channel_id="synthetic_no_provider", model_id="deterministic_fixture", configuration_revision=1,
            ), runtime_generation=run.generation,
        )

    def _execution_context(self, run, frozen, name: str):
        event = run.root_event
        invocation_id = frozen.invocation_id
        scope_key = work_mode_scope_key(event)
        catalog = frozen.capability_catalog
        grant = self.runtime.state.capability_disclosures.lookup_invocation_grant(
            invocation_id=invocation_id, llm_name=name,
        )
        thread = run.logical_work_thread
        caller = ToolExecutionCallerBinding(
            origin_kind=ToolExecutionOriginKind.MODEL, run_id=run.run_state.run_id, invocation_id=invocation_id,
            source_adapter=event.source.adapter, source_instance_id=event.source.instance_id,
            logical_thread_id=thread.thread_id if thread else None,
            logical_thread_generation=thread.generation if thread else None, thread_bound=thread is not None,
        )
        return ToolExecutionContext(
            run_id=run.run_state.run_id, invocation_id=invocation_id, event_id=event.event_id,
            source=event.source, actor=event.actor, session=event.session, control_mode=catalog.control_mode,
            work_mode=frozen.work_mode, work_mode_scope_key=scope_key, catalog_snapshot=catalog,
            reply_target=event.reply_target, cancellation_check=run.is_cancelled,
            logical_work_thread=thread, effect_gate=run.begin_effect, runtime_generation=run.generation,
            model_generation=run.generation, execution_context=event.execution, root_event=event,
            caller_binding=caller, invocation_grants={name: grant} if grant is not None else {}, provider_invocation_admitted_at=utc_now(),
            model_configuration_revision=1,
        )

    def _execute_frozen(self, run, frozen, name: str, arguments: dict) -> dict:
        catalog = frozen.capability_catalog
        if name not in {item.name for item in catalog.tools}:
            raise RuntimeError("fixture model decision selected a tool not disclosed in this invocation")
        definition = next(item for item in catalog.capabilities if item.llm_name == name)
        Draft202012Validator(definition.input_schema).validate(arguments)
        tool_context = self._execution_context(run, frozen, name)
        batch = self.runtime.executor.execute_ordered(
            [ToolCallItem(tool_name=name, arguments=arguments, provider_call_id=f"synthetic-call-{frozen.invocation_id}")],
            catalog=catalog, context=tool_context,
        )
        result = batch.results[0]
        if result.status != ToolExecutionStatus.SUCCEEDED:
            raise RuntimeError(f"{name}: {result.status.value}: {result.error_code}: {result.error_message}")
        return result.output

    def _export(self, context) -> dict:
        catalog = self._tool(context, "xingshi_migration_sources", {})
        revision = catalog["revision"]
        selected = [source for source in catalog["sources"] if source["kind"] == "m01_journal_sqlite"
                    or source.get("relation_name") == "fixture_custom_memory"]
        if len(selected) != 2:
            raise RuntimeError("actual source owner catalog did not expose M01 and the scoped custom table")
        captures = []
        for source in selected:
            captured = self._tool(context, "xingshi_migration_capture", capture_arguments(source["source_id"], revision))
            revision = captured["revision"]
            captures.append(captured)
        custom = next(item["material"] for item in captures if item["material"]["media_type"] == "text/csv")
        read = self._tool(context, "xingshi_migration_read", read_arguments(custom["material_id"], 65_536))
        custom_bytes = bytes.fromhex(read["content_hex"])
        if b"correct database-scoped synthetic row" not in custom_bytes or b"other workspace synthetic row" in custom_bytes:
            raise RuntimeError("source capture used the wrong workspace scope")
        guide = self._tool(context, "xingshi_migration_guide", guide_arguments(revision))
        sealed = self._tool(context, "xingshi_migration_seal", seal_arguments(guide["revision"]))
        return {"sealed": sealed, "captures": captures, "custom_scoped_row_verified": True}

    def _import(self, context) -> dict:
        catalog = self._tool(context, "xingshi_migration_sources", {})
        material = next(item for item in catalog["materials"] if item["owner"] == "m01_experience_journal")
        read = self._tool(context, "xingshi_migration_read", read_arguments(material["material_id"], 64))
        if not bytes.fromhex(read["content_hex"]).startswith(b"SQLite format 3\0"):
            raise RuntimeError("native selected package material is not the original M01 snapshot")
        prepared = self._tool(context, "xingshi_migration_prepare_memory", prepare_arguments(material["material_id"], catalog["revision"]))
        if prepared.get("completed") is not False:
            raise RuntimeError("preparation falsely reported target completion")
        return prepared
