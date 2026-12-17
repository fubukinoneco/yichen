"""Archived native conversation writers, run as a separate isolated process."""

from base64 import b64decode
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import sys
from time import monotonic, sleep, time_ns
from types import SimpleNamespace
from uuid import uuid4


PREFIX = "conversation.framework."
READ = "llm.interactive.events.read"
POLL = "host.conversation.schedule_poll"
NOW = 1_900_000_000_000
PLUGIN = "fixture.owner-review"
DECLARATION = "runtime/environment-request.v1.json"
PROPOSAL = {"kind": "computer_environment", "requirement": "Example runtime", "reason": "Optional note"}
IDENTITY = {"owner_person_id": "owner-review-person", "subject_id": "owner-review-principal",
            "workspace_id": "owner-review-workspace", "identity_epoch": "owner-review-epoch"}
ORIGINAL_ARCHIVE = "988e41e3a051c880caedb26c78b9c52440d0e993c451d7b43367c98070201ea7"
ENGINEERING_ORIGINAL = b"The original synthetic project notes.\n"
ENGINEERING_OLD_EDIT = "An edit made by the exact old native owner.\n"
BEICHEN_JOURNAL = "runtime_state/beichen_hub/sequence_protocol_invocations.sqlite3"
BEICHEN_RUNTIME_DB = "runtime_state/beichen_hub/runtime_state.sqlite3"
OCR_CONTENT_ROOT = "runtime_state/llm_core/ocr_model_credentials"
OCR_FIXTURE_MODEL = "synthetic-local-ocr-owner-witness"


def uid():
    return uuid4().hex


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def scope(row):
    return {"project_id": row["project_id"], "conversation_id": row["session"]["conversation_id"]}


class Gateway:
    def __init__(self, root):
        self.root = root
        self.actions = []
        self.browser = set()
        self.closes = []
        self.refuse_cleanup = False

    def request(self, **request):
        envelope = request["payload"]
        action, payload = envelope["action"], envelope["payload"]
        self.actions.append((action, payload))
        if action == "browser.close_owned":
            if self.refuse_cleanup:
                return {"closed": False}
            target = payload["conversation_id"]
            if target in self.browser:
                self.browser.remove(target)
                self.closes.append(target)
                return {"closed": 1}
            return {"closed": 0}
        return {
            "attachment.select": {"paths": [str(self.root / "visual.mp4")]},
            "directory.select": {"path": str(self.root / "original-project")},
            "plugin.select-directory": {"path": str(self.root / "plugin")},
            "project.archive.open": {"path": str(self.root / "original.zip")},
            "project.archive.parent": {"path": str(self.root / "archive-destination")},
            "project.archive.confirm": {"approved": True},
            "project.archive.current": {"current": True},
        }[action]


class EngineeringGateway(Gateway):
    def __init__(self, root):
        super().__init__(root)
        self.exported = []

    def request(self, **request):
        from core.yichen_llm_workbench.v2.browser_service_transport import BROWSER_SERVICE_HOST_OPERATION

        body = request["payload"]
        if request["operation"] == BROWSER_SERVICE_HOST_OPERATION:
            assert body["conversation_scope"]["owner_person_id"] == IDENTITY["owner_person_id"]
            if body["kind"] == "sequence_engineering_observation":
                return {"state": "observed"}
            assert body["kind"] == "sequence_visibility" and body["kind_group"] == "engineering"
            return {"state": "current", "availability_revision": 0}
        if body["action"] == "engineering.backup.save":
            payload = body["payload"]
            assert "path" not in payload
            data = b64decode(payload["bytes_base64"], validate=True)
            assert sha(data) == payload["sha256"]
            self.exported.append(data)
            return {"status": "saved", "display_name": "copy.txt", "size_bytes": len(data)}
        return super().request(**request)


@contextmanager
def opened(directory, *, identity=IDENTITY, gateway=None, engineering=False):
    from core.conversation_framework.native_host import NativeConversationHost
    from core.yichen_llm_workbench.v2.agent_runtime.contracts import ReadEventsRequest

    gateway = (EngineeringGateway(directory) if engineering else Gateway(directory)) if gateway is None else gateway
    models, tools = (), ()
    if engineering:
        from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS

        models = ("model-chat",)
        tools = tuple(ref for ref, item in ENGINEERING_TOOLS.items() if item.action == "write_text")
        assert len(tools) == 1
    roots = SimpleNamespace(data_root=directory / "data", resource_root=directory / "resources")
    roots.resource_root.mkdir(exist_ok=True)
    host = NativeConversationHost(roots=roots, model_options=lambda: models, tool_options=lambda: tools,
                                  gateway=gateway, enable_plugin_mcp=False)

    def wire(operation, payload):
        return {**identity, "operation": operation, "payload": payload}

    def call(operation, payload=None):
        request = wire(operation, {} if payload is None else payload)
        with host.invocation(request) as validated:
            if operation == READ:
                values = ReadEventsRequest.model_validate(validated.payload)
                return host.read_events(values.project_id, values.conversation_id,
                                        after_sequence=values.after_sequence, limit=values.limit)
            return host.dispatch(validated.operation, validated.payload)

    def cf(operation, /, **payload):
        return call(PREFIX + operation, payload)

    try:
        yield SimpleNamespace(host=host, call=call, cf=cf, wire=wire, gateway=gateway)
    finally:
        host.close()


def seed_direct_cold_history(lane, *, turn_state, effect_state, paused):
    from core.yichen_llm_workbench.v2.agent_runtime.queue import queue_event
    from core.yichen_llm_workbench.v2.agent_runtime.timeline import PhysicalTiming, segment_event_id

    session = lane.cf("session.create", project_id=None, mutation_id=uid(), title="Paused queue fixture")
    target = scope(session["session"])
    epoch = uid()
    turn = {"turn_id": uid(), "turn_epoch": epoch}
    receipts = []
    approval = None
    effect = None
    with lane.host.invocation(lane.wire(READ, target)):
        binding = lane.host.issue_binding(**target)
        binding.append_event(uid(), "turn.command", {**turn, "request_id": uid(),
            "request_sha256": "0" * 64, "action": "start", "disposition": "accepted"})
        binding.transition(turn["turn_id"], "queued")
        binding.transition(turn["turn_id"], "running")
        binding.append_event(uid(), "turn.state", {**turn, "state": "running"})
        binding.append_event(uid(), "message", {
            **turn, "role": "user", "text": "Persisted conversation text"})
        for text in ("Old pending one", "Old pending two"):
            queue = binding.read_queue()
            entry = {"entry_id": uid(), "turn_id": uid(), "turn_epoch": epoch, "text": text,
                     "attachment_ids": [], "model_option_ref": None, "_owner": {
                         "subject_id": binding.subject_id, "owner_epoch": binding.owner_epoch,
                         "revision": binding.authority_revision}}
            receipt = {key: entry[key] for key in ("entry_id", "turn_id", "turn_epoch")}
            receipt.update(request_id=uid(), request_sha256="0" * 64, action="queue",
                           disposition="queued", revision=queue["revision"] + 1)
            binding.append_event(uid(), "queue.state", queue_event(queue, [*queue["entries"], entry],
                paused=False, record=entry, receipt=receipt, receipt_subject=binding.subject_id))
            receipts.append(receipt)
        if effect_state is not None:
            settled = {**turn, "effect_id": "attempt-" + uid()}
            binding.append_event(uid(), "effect.state", {**settled, "state": "dispatching"})
            step = uid()
            marker = PhysicalTiming.model("model", step, turn["turn_id"], epoch).marker
            effect = {**turn, "effect_id": "attempt-" + step}
            binding.append_event(segment_event_id(marker), "effect.state", {**effect, "state": "dispatching",
                "timing": [marker]})
            binding.append_event(uid(), "effect.state", {**settled, "state": "observed"})
            if effect_state == "unknown":
                binding.append_event(uid(), "effect.state", {**effect, "state": "unknown"})
        if turn_state != "running":
            binding.transition(turn["turn_id"], turn_state)
            binding.append_event(uid(), "turn.state", {**turn, "state": turn_state})
        if turn_state == "waiting_approval":
            approval = {"approval_id": uid(), "action_sha256": "a" * 64, "permission_revision": "b" * 64}
            with lane.host._guard:
                lane.host._append(target["conversation_id"], uid(), "approval.requested", {**approval, **turn,
                    "status": "pending", "mode": "user_approval", "action": "fixture", "ref": "fixture.approval",
                    "expires_at_unix_ms": NOW, "preview": {}})
        if paused:
            queue = binding.read_queue()
            binding.append_event(uid(), "queue.state", queue_event(queue, queue["entries"], paused=True))
        revision = binding.read_queue()["revision"]
    return {"scope": target, "turn": turn, "receipts": receipts, "effect": effect, "approval": approval,
            "revision": revision, "turn_state": turn_state, "effect_state": effect_state}


def engineering_edit(lane, target, *, previous, proposed):
    from core.conversation_framework.engineering_tools import ENGINEERING_TOOLS, run_engineering_effect

    with lane.host.invocation(lane.wire(READ, target)):
        binding = lane.host.issue_binding(**target)
        turn = {"turn_id": uid(), "turn_epoch": uid()}
        binding.append_event(uid(), "turn.command", {**turn, "request_id": uid(), "request_sha256": "a" * 64,
            "action": "start", "disposition": "accepted", "model_option_ref": "model-chat", "text": "Fixture edit only"})
        binding.transition(turn["turn_id"], "queued")
        binding.transition(turn["turn_id"], "running")
        binding.append_event(uid(), "turn.state", {**turn, "state": "running"})

        [ref] = [ref for ref, item in ENGINEERING_TOOLS.items() if item.action == "write_text"]
        args = {"path": "notes.txt", "expected_sha256": sha(previous), "content": proposed}
        backend = lane.host.engineering_tool_bundle(checked_at_unix_ms=1).backends[ref]
        execution, attempt = uid(), uid()
        call = SimpleNamespace(descriptor_ref=ref, arguments=args)
        turn_view = SimpleNamespace(binding=binding, execution_id=execution, turn_id=turn["turn_id"], engineering_sequence_revision=0)
        request = SimpleNamespace(descriptor_ref=ref, arguments=args, execution_id=execution, source_artifacts=(),
                                  request_sha256="b" * 64, attempt_ref=attempt, idempotency_key=attempt, generation=1,
                                  deadline_unix_ms=time_ns() // 1_000_000 + 10_000)
        ctx = SimpleNamespace(assert_request=lambda _: None,
            execution_control=lambda: SimpleNamespace(assert_current_authority=lambda **_: None),
            is_cancelled=lambda: False, remaining_timeout_ms=lambda: 10_000)

        def physical_effect(_turn, _call, *, record, authorize_dispatch):
            assert authorize_dispatch()
            return backend.execute(request, context=ctx)

        outcome = run_engineering_effect(physical_effect, turn_view, call, record=None,
                                         authorize_dispatch=lambda: binding.authorize("tool", ref, args))
        assert outcome.executed is True and outcome.effect is not None, outcome
        binding.transition(turn["turn_id"], "completed")
        binding.append_event(uid(), "turn.state", {**turn, "state": "completed"})
        return outcome.payload


@contextmanager
def local_speech_manager(directory, store):
    from core.llm_core.artifacts import ArtifactManager
    from core.llm_core.contracts import MediaSettings, RuntimeConfig
    from core.llm_core.llm_manager import LLMManager, SovitsPaths
    from core.llm_core.remote_call.registry import ProviderRegistry

    artifacts = ArtifactManager(MediaSettings(allowed_local_roots=[str(directory)], artifact_dir=str(directory / "artifacts")))
    manager = LLMManager(store.load_registered_channels(), RuntimeConfig(), artifacts,
        registry=ProviderRegistry(directory / "no-external-providers"), shared_channel_store=store,
        sovits_paths=SovitsPaths(directory, directory / "resources", model_asset_root=directory / "model-bank"))
    try:
        yield manager
    finally:
        manager.close()


def seed_local_channels(directory):
    from core.llm_core.config_store import ConfigStore
    from core.llm_core.contracts import ChannelConfig, ModelSpec, Operation
    from core.llm_core.search_channels import BeichenSearchChannels

    explicit_root = directory / "explicit-speech-models"
    explicit_root.mkdir()
    store = ConfigStore(directory / "channel-config")
    store.initialize_channels()
    for role, model, operation, options in (
        ("stt", "sensevoice_zh_int8", Operation.SPEECH_TO_TEXT, {"model_root": str(explicit_root), "num_threads": 2}),
        ("tts", "vits_aishell3_zh_int8", Operation.TEXT_TO_SPEECH, {"num_threads": 3}),
    ):
        store.add_channel(ChannelConfig(channel_id="local_" + role, provider_id="local", adapter="local_placeholder",
            channel_role=role, enabled=True, activation_explicit=True, options=options,
            models=[ModelSpec(model_id=model, provider_model=model, operations={operation})]))
    with local_speech_manager(directory, store) as manager:
        assert manager.catalog_adapter("local_stt").speech._model_root == explicit_root
        assert manager.catalog_adapter("local_tts").speech._model_root != directory / "model-bank/models"
        routes = [list(key) for key in manager.capture_routes()._routes]
        assert len(routes) == 2

    path = directory / "search" / "search_channels.json"
    old_search = BeichenSearchChannels(path).apply({"expected_revision": 0, "mutation_kind": "replace_policy",
        "backend": "local_no_api", "default_limit": 7, "request_timeout_seconds": 12.5})
    assert json.loads(path.read_bytes())["schema_version"] == "1.0"
    return {"catalog": store.load_registered_channels().model_dump(mode="json"), "routes": routes, "search": old_search}


def seed_beichen_journal(directory):
    from core.beichen_hub.sequence_protocol.invocation_journal import ProtocolInvocationPin, SQLiteProtocolInvocationJournal

    journal = SQLiteProtocolInvocationJournal(directory / BEICHEN_JOURNAL)
    assert journal.start() == 0
    roles = {"completed": "inv_" + "1" * 32, "running": "inv_" + "2" * 32, "awaiting_child": "inv_" + "3" * 32}
    operation = "original-parent-operation"
    for status, invocation_id in roles.items():
        journal.begin(ProtocolInvocationPin(invocation_id, "synthetic.journal-owner", "1.0.0",
            {"kind": "fixture", "owner_person_id": IDENTITY["owner_person_id"]}, registry_generation=3,
            input_hash="a" * 64, script_manifest_hash="c" * 64, parent_operation_id=operation))
        fact = {"admission": "synthetic-" + status, "effect_seen": status == "completed"}
        journal.record_node(invocation_id, node_id="fixture-read", status="admitted", receipt=fact)
    journal.finish(roles["completed"], status="completed", output_hash="b" * 64)
    checkpoint = {"parent_operation_id": operation, "current_node_id": "fixture-read", "binding_context_version": 1,
                  "pending_child_receipt": {"dispatch_ref": "synthetic-child-receipt", "state": "accepted"}}
    journal.suspend(roles["awaiting_child"], checkpoint)
    return {"roles": roles, "records": {name: journal.read(row) for name, row in roles.items()}, "checkpoint": checkpoint}


@contextmanager
def beichen_runtime_state(directory):
    from core.beichen_hub.state_store import RuntimeStateConfig, RuntimeStateService

    database = directory / BEICHEN_RUNTIME_DB
    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(database.parent), database=database.name))
    state.prepare_storage()
    try:
        yield state
    finally:
        state.stop()


def add_synthetic_outbound_intent(state, label):
    from core.beichen_hub.contracts import OutboundSendRequest
    from core.beichen_hub.outbound import OutboundMessagingController, OutboundRouteRegistry, stable_outbound_route

    route = stable_outbound_route(owner_id=IDENTITY["owner_person_id"], principal_id="synthetic-principal",
        connector_id="native.interaction.main", connector_instance="native-default", display_label="Synthetic desktop",
        channel_kind="desktop_conversation", physical_target={"session_id": "synthetic-session",
            "workspace_id": IDENTITY["workspace_id"], "origin_session_id": "synthetic-session"}, route_revision=1)
    registry = OutboundRouteRegistry()
    registry.replace(owner_id=route.owner_id, principal_id=route.principal_id, routes=(route,))
    controller = OutboundMessagingController(state.outbound_intents, registry)
    intent = controller.request_send(owner_id=route.owner_id, principal_id=route.principal_id,
        request=OutboundSendRequest(route_id=route.route_id, expected_route_revision=route.route_revision,
                                   text=label, idempotency_key=label, reason="offline fixture only"))
    return intent, controller


def seed_beichen_runtime_state(directory):
    from core.beichen_hub.contracts import OutboundIntentStatus, OutboundSegmentReceipt, OutboundSegmentStatus

    with beichen_runtime_state(directory) as state:
        owner = state.outbound_intents
        receipts = {}
        for status in ("acked", "leased", "sending"):
            intent, controller = add_synthetic_outbound_intent(state, "original-" + status)
            leased = owner.claim_intent(intent.intent_id, consumer_id="synthetic-observer")
            assert leased.lease_id
            if status == "acked":
                result = owner.settle_leased(leased.intent_id, consumer_id="synthetic-observer", lease_id=leased.lease_id,
                    status=OutboundIntentStatus.ACKED, segments=(OutboundSegmentReceipt(ordinal=0,
                        status=OutboundSegmentStatus.ACKED, crossed_send_boundary=True,
                        platform_receipt_id="synthetic-original-terminal-receipt"),))
            elif status == "sending":
                # Record only the persisted pre-effect boundary. No connector or publisher exists.
                result = controller.begin_sending(leased.intent_id, consumer_id="synthetic-observer", lease_id=leased.lease_id)
            else:
                result = leased
            assert result.status.value == status
            assert owner.inspect(result.intent_id) == result
            receipts[status] = result.model_dump(mode="json")
    return receipts


def ocr_content_store(directory, revision="original-v1"):
    from core.llm_core.ocr.credentials import OcrContentCredentialStore, OcrCredentialSpec

    spec = OcrCredentialSpec(model_id=OCR_FIXTURE_MODEL, model_path_environments=("YICHEN_SYNTHETIC_OCR_INPUT",),
        revision_environment="", dependency_modules=(), configured_model_roots=(directory / "synthetic-ocr-input",),
        configured_revision=revision)
    return OcrContentCredentialStore(directory / OCR_CONTENT_ROOT, (spec,),
        runtime_paths=(directory / "synthetic-ocr-runtime.bin",), max_managed_model_bytes=65536, max_dependency_bytes=65536)


def seed_ocr_content(directory):
    material = directory / "synthetic-ocr-input"
    material.mkdir()
    (material / "test-weights.bin").write_bytes(b"Original fictional model content. No executable model.")
    (directory / "synthetic-ocr-runtime.bin").write_bytes(b"Fictional runtime witness, never executed.")
    owner = ocr_content_store(directory)
    view = owner.prepare_frozen_now(OCR_FIXTURE_MODEL)
    assert view.state == "ready" and view.credential is not None, view.reason_code
    assert view.credential.schema_version == 3 and not owner.preparer_thread_active
    owner.verify_execution_content(view.credential)
    return view.credential.model_dump(mode="json")


def poll(lane, runtime):
    with lane.host.invocation(lane.wire(POLL, {}), _schedule_current=lambda: True):
        return lane.host._schedule_dispatch.poll(cancelled=lambda: False, fresh=lambda: True,
            effect_current=lambda: True, select_host=lambda **_: runtime, runtime_current=lambda _: True)


class Admission:
    """Only the interactive transport is synthetic; production owner appends and binds."""

    def __init__(self, *, lost_reply=False):
        self.calls = []
        self.lost_reply = lost_reply

    def dispatch_interactive(self, *, binding, operation, request):
        from core.conversation_framework.schedule_dispatch import _start_digest

        assert operation == "llm.interactive.turn.start"
        self.calls.append(request)
        fact = {"request_id": request.request_id, "request_sha256": _start_digest(request), "action": "start",
                "disposition": "accepted", "turn_id": uid(), "turn_epoch": uid()}
        binding.append_event(uid(), "turn.command", fact)
        binding.append_event(uid(), "turn.state", {**fact, "state": "completed"})
        if self.lost_reply:
            raise RuntimeError("fixture lost reply after durable start and terminal")
        return fact


@contextmanager
def sequence_owners(base):
    from core.beichen_hub import CapabilityRegistry, JsonPersonaStateStore, RuntimeStateConfig, RuntimeStateService
    from core.beichen_hub.capabilities.disclosure_directory import CapabilityDisclosureDirectory
    from core.beichen_hub.capabilities.workbench_control import WorkbenchControlCapabilityProvider
    from core.beichen_hub.sequence_protocol.guidance import StandardGuidanceProvider
    from core.beichen_hub.sequence_protocol.monitoring_owner import SequenceProtocolMonitor
    from core.beichen_hub.sequence_protocol.registry import AbilityProtocolRegistry
    from core.beichen_hub.sequence_protocol.resources_access import SequenceResourcesAccess
    from core.beichen_hub.sequence_protocol.shared_mcp_broker import SharedMcpBroker
    from core.beichen_hub.sidecar_protocol import SidecarHostGateway

    state = RuntimeStateService(config=RuntimeStateConfig(data_directory=str(base / "state")))
    state.prepare_storage()
    registry = CapabilityRegistry(providers=(WorkbenchControlCapabilityProvider(None),),
        persona_store=JsonPersonaStateStore(base / "persona.json"),
        disclosure_directory=CapabilityDisclosureDirectory(state.capability_directory))
    protocols = {item.protocol_id: item for item in StandardGuidanceProvider().load()}
    protocol_owner = SimpleNamespace(get=protocols.__getitem__, pin=AbilityProtocolRegistry().pin)
    monitor = SequenceProtocolMonitor(base / "monitor.sqlite3")
    registry.start()
    monitor.start()
    eventually(lambda: monitor.health()["status"] == "running")
    managed = SimpleNamespace(monitoring=monitor)
    author = SimpleNamespace(binding_resolver=SimpleNamespace(mcp_owner=managed))
    access = SequenceResourcesAccess(state, author, protocol_owner, registry)
    app = SimpleNamespace(tool_package_author=author, managed_mcp_owner=managed, runtime_state=state,
                          sequence_resources_access=access, sequence_protocols=protocol_owner)
    broker = SharedMcpBroker(app, SidecarHostGateway(), native_owner_person=IDENTITY["owner_person_id"])
    try:
        yield access, broker, monitor
    finally:
        broker.close()
        monitor.stop()
        eventually(lambda: monitor.health()["status"] == "stopped")
        registry.stop()
        state.stop()


def eventually(condition):
    deadline = monotonic() + 5
    while monotonic() < deadline:
        if condition():
            return
        sleep(0.015)
    raise AssertionError("synthetic owner did not finish its observation")


def sequence_edit(access, operation, group, enabled, *, expected_revision=None, identity=IDENTITY):
    from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget

    target = CallerAccessTarget(kind="tool_group", id=group)
    return access.set_flags(operation_id=operation, actor_id=identity["owner_person_id"], caller="native_admin",
        target=target, flags={"beichen": True, "workbench": enabled}, changed_field="workbench",
        expected_revision=access.visibility_revision() if expected_revision is None else expected_revision,
        authorize=lambda actor, caller, selected: (actor, caller, selected) == (
            IDENTITY["owner_person_id"], "native_admin", target))


def sequence_control(broker, resource, identity=IDENTITY):
    return broker.handle("mcp_offer", {"workbench_control": {"resource": resource, "scope": {
        **identity, "project_id": "a" * 32, "conversation_id": "b" * 32, "owner_epoch": 0,
        "workbench_worker": IDENTITY["owner_person_id"] + ":1"}}})


def sequence_observation(broker, group, execution, phase, **facts):
    return broker.handle("mcp_offer", {"tool_group_observation": {"owner_person_id": IDENTITY["owner_person_id"],
        "observation": {"package_id": group, "version_sha256": "d" * 64,
                        "execution_id": execution, "attempt_ref": "synthetic-attempt", "phase": phase,
                        "execution_harness": "workbench", **facts}}})


def sequence_snapshots(monitor, group):
    from core.beichen_hub.sequence_protocol.monitoring_owner import owned_monitoring_resource

    return [item.model_dump(mode="json") for item in monitor.query(
        owned_monitoring_resource("tool_group", group), execution_harness="workbench").snapshots]


@contextmanager
def skill_author(base):
    from core.beichen_hub import CapabilitiesConfig, CapabilityRegistry, JsonPersonaStateStore
    from core.beichen_hub.capabilities.tool_package_author import ToolPackageAuthor
    from core.beichen_hub.capabilities.tool_package_provider import CurrentToolBindingResolver
    from core.beichen_hub.sequence_protocol.managed_skill_owner import ManagedSkillOwner

    # Real owned package parser/registration, with no child execution service.
    owner = ManagedSkillOwner(service=SimpleNamespace(), runtime=SimpleNamespace(monitoring=None))
    author = ToolPackageAuthor(base / "tool-author", binding_resolver=CurrentToolBindingResolver(skill_owner=owner))
    registry = CapabilityRegistry(providers=(author,), persona_store=JsonPersonaStateStore(base / "persona.json"),
                                config=CapabilitiesConfig())
    author.registry = registry
    registry.start()
    try:
        def context(operation):
            return SimpleNamespace(current_execution_id=operation, catalog_snapshot=SimpleNamespace(
                capabilities=registry.directory_inventory(), generation=registry.generation))

        yield author, context
    finally:
        registry.stop()


def skill_candidate(author, context, suffix, *, body):
    from core.beichen_hub.sequence_protocol.standard_skill_package import from_standard_skill_archive

    definition, material = from_standard_skill_archive({
        "upgrade-demo/SKILL.md": ("---\nname: upgrade-demo\ndescription: Synthetic owner witness\n---\n" + body + "\n").encode(),
        "upgrade-demo/references/note.md": b"Original material.\n",
    })
    created = author.create({"definition": definition.model_dump(mode="json"),
        "required_paths": list(material),
        "text_materials": [{"path": path, "text": raw.decode()} for path, raw in material.items()]},
        context("create-skill-" + suffix))
    return created, definition


def command_workspace(directory, program, *, write_old=False):
    from unittest.mock import patch
    from core.shared import windows_mxc_installation as mxc
    from core.conversation_framework import FrameworkActor, FrameworkError
    from core.conversation_framework.directory_grants import ProjectDirectoryAuthority
    from core.conversation_framework.engineering_mxc import managed_workspace_parent

    application_data = directory / "installation-data"
    sidecar_data = application_data / "sidecars/llm-workbench/disposable-owner"
    sidecar_data.mkdir(parents=True, exist_ok=True)
    local = directory / "isolated-localappdata"
    local.mkdir(exist_ok=True)
    resources = program / "runtime/llm-workbench-sidecar/_internal"
    with patch.object(mxc, "windows_local_appdata", return_value=local), patch.object(sys, "frozen", True, create=True):
        host = mxc.MxcHost.discover(resources, sidecar_data, "llm-workbench")
        assert host is not None and host.program == program and host.app_data == application_data
        home = managed_workspace_parent(SimpleNamespace(resource_root=resources, data_root=sidecar_data))
        assert home == host.workspace_root / "workbench" and home.is_relative_to(local)
    grants = sidecar_data / "project_directories"
    actor, project_id = FrameworkActor("project-owner", "project-workspace"), "c" * 32
    authority = ProjectDirectoryAuthority(grants, native_select=lambda: None, managed_workspace_parent=home)
    try:
        if write_old:
            authority.create_internal(actor, project_id)
        original = authority.resolve_grant(actor, project_id)
        assert original.is_relative_to(home)
        try:
            authority.resolve_grant(FrameworkActor("project-owner", "other-workspace", core_admin=True), project_id)
        except FrameworkError as error:
            assert error.code == "conversation.framework.directory_grant_denied"
        else:
            raise AssertionError("wrong workspace obtained retained project grant")
        note = original / "notes.txt"
        if write_old:
            note.write_bytes(b"Original synthetic workbench file.\n")
        assert note.read_bytes() == b"Original synthetic workbench file.\n"
        grant = grants / "grants" / (project_id + ".json")
        return {"relative_workspace": home.relative_to(local).as_posix(), "cache_id": host.tool_cache.name,
                "project_relative": original.relative_to(local).as_posix(), "material_sha256": sha(note.read_bytes()),
                "grant_sha256": sha(grant.read_bytes())}
    finally:
        authority.close()


def seed(lane, case, *, program=None):
    if case == "direct-cold-queue":
        return seed_direct_cold_history(lane, turn_state="running", effect_state="dispatching", paused=False)

    from core.conversation_framework import FrameworkError, schedule_control, schedule_dispatch

    target, neighbor = [lane.cf("session.create", mutation_id=uid(), project_id=None,
        title="Same title", permission_mode="user_approval")["session"] for _ in range(2)]
    main = scope(target)
    peer = scope(neighbor)
    with lane.host.invocation(lane.wire(READ, main)):
        for key in (main, peer):
            lane.host.issue_binding(**key).append_event(uid(), "context.state", {
                "turn_id": uid(), "turn_epoch": uid(), "input_limit_tokens": 1024,
                "output_reserve_tokens": 256, "soft_limit_tokens": 768, "window_tokens": 1280,
                "input_tokens": 24, "media_tokens": None, "source": "estimate", "window_source": "configured",
            })
    report = {"target": target, "neighbor": neighbor, "target_history": lane.call(READ, main)["events"],
              "peer_history": lane.call(READ, peer)["events"]}
    if case == "history":
        path = lane.gateway.root / "visual.mp4"
        path.write_bytes(b"\0\0\0\x1cftypmp42" + b"\xff" * (1024 * 1024))
        pick = lane.cf("attachment.select", **main, request_id=uid(), limit=1)
        report["attachment"] = lane.cf("attachment.add", **main, request_id=uid(),
            selection_ref=pick["items"][0]["selection_ref"])["attachment"]
        if (lane.gateway.root / "original.zip").exists():
            base = "project.plugin.archive."
            preview = lane.cf(base + "preview_import")
            receipt = lane.cf(base + "import", preview_ref=preview["preview_ref"], destination="choose")
            report["import"] = receipt
            chats = {row["title"]: row for row in lane.cf("session.list")["sessions"]}
            report["imported"] = scope(chats["Synthetic check"])
            report["empty"] = scope(chats["Imported empty chat"])
    elif case == "history-full":
        from core.conversation_framework.schedule_dispatch import _start_digest
        from core.yichen_llm_workbench.v2.agent_runtime.contracts import StartTurnRequest

        request = StartTurnRequest(**main, request_id=uid(), text="Original question")
        with lane.host.invocation(lane.wire(READ, main)):
            binding = lane.host.issue_binding(**main)
            turn = {"turn_id": uid(), "turn_epoch": uid()}
            binding.append_event(uid(), "turn.command", {**turn, "request_id": request.request_id,
                "request_sha256": _start_digest(request), "action": "start", "disposition": "accepted"})
            for kind, text in (("user_message", request.text), ("assistant_message", "Original answer")):
                final = uid()
                binding.append_event(uid(), "item.completed", {**turn, "item_id": final, "text": text,
                    "part_index": 0, "complete": True, "item_type": kind})
            binding.append_event(uid(), "turn.state", {**turn, "state": "completed", "final_item_id": final})
        report["target_history"] = lane.call(READ, main)["events"]
        report["last_final_item_id"] = final
    elif case == "plugin":
        directory = lane.gateway.root / "plugin"
        (directory / "runtime").mkdir(parents=True)
        (directory / DECLARATION).write_text(json.dumps(PROPOSAL), encoding="utf-8")
        (directory / "page.html").write_text("<p>Owner note</p><script>DO_NOT_EXPOSE()</script>", encoding="utf-8")
        (directory / "yichen-plugin.json").write_text(json.dumps({
            "schema_id": "yichen.llm_workbench.plugin.v1", "plugin_id": PLUGIN, "version": "1",
            "display_name": "Same title", "files": ["page.html", DECLARATION], "page": "page.html",
        }), encoding="utf-8")
        preview = lane.cf("plugin.import.preview", request_id=uid())
        install = lane.cf("plugin.import.commit", expected_revision=preview["revision"],
                          mutation_id=uid(), preview_id=preview["preview_id"])
        lane.cf("plugin.enable", enabled=True, expected_revision=lane.cf("plugin.list")["revision"],
                mutation_id=uid(), plugin_id=PLUGIN)
        report["plugin"] = {"plugin_id": PLUGIN, "expected_digest": install["plugin"]["package_digest"]}
        report["catalog"] = lane.cf("plugin.list")
    elif case == "schedule":
        clock = [NOW]
        schedule_control.time_ns = lambda: clock[0] * 1_000_000
        schedule_dispatch._now_ms = lambda: clock[0]
        definition = {"title": "Recurring", "prompt": "Synthetic due record", "missed_policy": "latest",
                      "target": {"kind": "existing_conversation", **main},
                      "timing": {"kind": "interval", "start_unix_ms": NOW, "interval_seconds": 60}}
        def create(operation, value):
            return lane.cf("schedule.create", operation_id=operation, definition=value)["result"]

        report["plan"] = create("old-plan", definition)
        run = Admission()
        assert poll(lane, run)["claimed"] == 1
        assert poll(lane, run)["reconciled"] == 1
        assert len(run.calls) == 1
        clock[0] += 1000
        report["unknown"] = create("old-unknown", {**definition, "title": "Unknown",
            "timing": {"kind": "once", "at_unix_ms": clock[0]}})
        run = Admission(lost_reply=True)
        try:
            poll(lane, run)
        except FrameworkError as error:
            assert error.code == PREFIX + "schedule_poll_unavailable", error
        else:
            raise AssertionError("lost reply was not reported")
        assert len(run.calls) == 1
        values = lane.host._schedule_control._store.snapshot().occurrences.values()
        report["occurrences"] = {row.schedule.schedule_id: row.model_dump(mode="json") for row in values}
        assert {row["outcome"] for row in report["occurrences"].values()} == {"completed", "unknown"}
    elif case == "local-metadata":
        from core.beichen_hub.application import RuntimeHubSettingsStore
        from core.beichen_hub.agent import AgentConfig
        from core.beichen_hub.responsibility import ResponsibilityConfig

        original = lane.gateway.root / "original-project"
        original.mkdir()
        (original / "notes.txt").write_bytes(b"Original synthetic project material\n")
        pick = lane.cf("project.directory.select", request_id=uid())
        project_request = {"mutation_id": uid(), "title": "Original project",
                           "directory_selection_ref": pick["directory_selection_ref"]}
        project = lane.cf("project.create", **project_request)["project"]
        report["project"] = project
        report["receipt_request"] = project_request
        report["project_receipt"] = lane.cf("mutation.receipt", operation="project.create", request=project_request)
        session = lane.cf("session.create", mutation_id=uid(), project_id=project["project_id"],
                          title="Original project conversation", permission_mode="user_approval")["session"]
        report["project_session"] = session
        report["compaction"] = lane.cf("compaction.preferences.set", retain_percent=25, expected_revision=0)
        report["sequence"] = lane.cf("sequence.preferences.set", enabled=False, expected_revision=0)

        path = lane.gateway.root / "hub-settings" / "hub_settings.json"
        settings = RuntimeHubSettingsStore(path)
        settings.write_agent_config(AgentConfig(max_context_tokens=96_000, reserved_output_tokens=1_024))
        changed = settings.update_module01_runtime(expected_revision=0,
            agent_updates={"max_context_tokens": 96_000, "reserved_output_tokens": 1_024,
                           "max_transcript_bytes": 4 * 1024 * 1024},
            responsibility_updates={"initial_model_output_tokens": 90_000},
            agent_base=AgentConfig(), responsibility_base=ResponsibilityConfig())
        report["hub"] = changed.model_dump(mode="json")
    elif case == "sequence-owners":
        from core.shared.workbench_control_wire import WORKBENCH_CONTROL_GROUP, WORKBENCH_SCHEDULE_GROUP
        from core.beichen_hub.sequence_protocol.caller_access import CallerAccessTarget

        with sequence_owners(lane.gateway.root / "sequence") as (access, broker, monitor):
            conversation = CallerAccessTarget(kind="tool_group", id=WORKBENCH_CONTROL_GROUP)
            assert access.inspect(conversation).flags.workbench is False
            report["explicit_off"] = sequence_edit(access, "old-explicit-off", WORKBENCH_CONTROL_GROUP, False)
            assert report["explicit_off"]["revision"] == 0 and not report["explicit_off"]["changed"]
            assert sequence_control(broker, "schedule") == {"state": "current", "revision": 0}
            assert sequence_observation(broker, WORKBENCH_SCHEDULE_GROUP, "interactive-old-done", "start") == {"state": "observed"}
            assert sequence_observation(broker, WORKBENCH_SCHEDULE_GROUP, "interactive-old-done", "terminal", outcome="succeeded") == {"state": "observed"}
            assert sequence_observation(broker, WORKBENCH_SCHEDULE_GROUP, "interactive-old-pending", "start") == {"state": "observed"}
            eventually(lambda: any(item["outcome"] == "succeeded" for item in sequence_snapshots(monitor, WORKBENCH_SCHEDULE_GROUP)))
            report["old_schedule_receipt"] = sequence_edit(access, "old-schedule-off", WORKBENCH_SCHEDULE_GROUP, False)
            assert report["old_schedule_receipt"]["revision"] == 1
            report["old_monitor"] = next(item for item in sequence_snapshots(monitor, WORKBENCH_SCHEDULE_GROUP)
                                         if item["outcome"] == "succeeded")

        with skill_author(lane.gateway.root / "skill") as (author, context):
            first, definition = skill_candidate(author, context, "old", body="Return the recorded note.")
            checked = author.validate(first["candidate_id"], context("validate-skill-old"))
            assert checked["valid"], checked["issues"]
            report["skill_receipt"] = author.register(first["candidate_id"], None, context("register-skill-old"))
            head = author.read_current_owned_head(definition.package_id, definition.binding.kind)
            assert head is not None and head.revision == 1
            report["skill_head"] = {"package_id": definition.package_id, "candidate_id": head.candidate_id,
                                   "definition": head.definition.model_dump(mode="json"),
                                   "manifest": head.manifest.model_dump(mode="json"),
                                   "accepted": head.accepted.model_dump(mode="json"),
                                   "materials": {path: sha(raw) for path, raw in head.materials.items()}}
    elif case == "command-workspace":
        assert program is not None
        report["command_workspace"] = command_workspace(lane.gateway.root, program, write_old=True)
    elif case == "engineering-backup":
        root = lane.gateway.root / "original-project"
        root.mkdir()
        path = root / "notes.txt"
        path.write_bytes(ENGINEERING_ORIGINAL)
        pick = lane.cf("project.directory.select", request_id=uid())
        project = lane.cf("project.create", mutation_id=uid(), title="Original engineering project",
                          directory_selection_ref=pick["directory_selection_ref"])["project"]
        report["engineering"] = scope(lane.cf("session.create", mutation_id=uid(), project_id=project["project_id"],
            title="Original engineering session", permission_mode="full")["session"])
        edit = engineering_edit(lane, report["engineering"], previous=ENGINEERING_ORIGINAL, proposed=ENGINEERING_OLD_EDIT)
        assert path.read_bytes() == ENGINEERING_OLD_EDIT.encode()
        report["engineering_old_ref"] = edit["backup_ref"]
        report["engineering_old_list"] = lane.cf("engineering.backups.list", **report["engineering"])
        assert [row["backup_ref"] for row in report["engineering_old_list"]["backups"]] == [edit["backup_ref"]]
    elif case == "local-channels":
        report["local_channels"] = seed_local_channels(lane.gateway.root)
    elif case == "beichen-journal":
        report["invocation_journal"] = seed_beichen_journal(lane.gateway.root)
    elif case == "beichen-runtime-state":
        report["runtime_state"] = seed_beichen_runtime_state(lane.gateway.root)
    elif case == "ocr-content-credentials":
        report["ocr_content"] = seed_ocr_content(lane.gateway.root)
    return report


def _run(source, manifest, pinned_manifest, directory, case):
    raw = manifest.read_bytes()
    assert sha(raw) == pinned_manifest
    release = json.loads(raw)
    input_path = manifest.parent / "release-source-inputs.json"
    encoded = input_path.read_bytes()
    [item] = [row for row in release["program_files"] if row["path"] == input_path.name]
    assert (item["sha256"], item["size_bytes"]) == (sha(encoded), len(encoded))
    inputs = json.loads(encoded)
    assert inputs["source_revision"] == release["source_revision"]
    pins = {row["path"]: None if row.keys() == {"path", "deleted"} and row["deleted"] is True
            else (row["sha256"], row["size_bytes"]) for row in inputs["files"]}

    sys.path.insert(0, str(source))
    with opened(directory, engineering=case == "engineering-backup") as lane:
        if case == "command-workspace":
            descriptor = manifest.parent / "runtime/windows-command-sandbox/manifest.json"
            raw_descriptor = descriptor.read_bytes()
            [row] = [item for item in release["program_files"] if item["path"] == descriptor.relative_to(manifest.parent).as_posix()]
            assert (row["sha256"], row["size_bytes"]) == (sha(raw_descriptor), len(raw_descriptor))
        report = seed(lane, case, program=manifest.parent)
    checked_paths = []
    for name, module in tuple(sys.modules.items()):
        if name != "core" and not name.startswith("core."):
            continue
        file = getattr(module, "__file__", None)
        if file is None:  # namespace package
            continue
        path = Path(file).resolve()
        key = path.relative_to(source).as_posix()
        content = path.read_bytes()
        assert pins.get(key) == (sha(content), len(content)), key
        checked_paths.append(key)
    required = {"core/conversation_framework/native_host.py"}
    if case == "direct-cold-queue":
        required.update({"core/conversation_framework/owner.py", "core/yichen_llm_workbench/v2/agent_runtime/queue.py",
                         "core/yichen_llm_workbench/v2/conversations/history.py"})
    assert required <= set(checked_paths)
    report["source"] = {"build_id": release["build_id"], "source_revision": release["source_revision"],
                        "manifest_sha256": pinned_manifest, "files_checked": len(checked_paths)}
    print(json.dumps(report))


if __name__ == "__main__":
    src, release_manifest, manifest_sha, scratch, purpose = sys.argv[1:]
    _run(Path(src).resolve(), Path(release_manifest), manifest_sha, Path(scratch), purpose)
