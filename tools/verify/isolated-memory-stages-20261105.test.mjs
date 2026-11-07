import assert from "node:assert/strict";
import { test } from "node:test";
import { requireNoModelRoutes, runMemoryStage, observeUnusedWorkbench } from "./isolated-memory-stages-20261105.mjs";
import { description } from "./isolated-live-acceptance-20261104.mjs";

function fixture({ failMaintain = false, enabled = false, busyRead = false } = {}) {
  const identity = { session_kind: "formal_device", person_id: "a".repeat(64), device_id: "b".repeat(32), personal_workspace_id: "c".repeat(32) };
  const author = { actor_kind: "human", actor_id: "d".repeat(64), display_name: "Synthetic", source_device_id: identity.device_id,
    source_workspace_id: identity.personal_workspace_id, avatar_data_url: null };
  const target = { canonical_memory_id: "synthetic-memory", workspace_id: "synthetic-database", created_at: "2026-11-05T00:00:00Z",
    modified_at: "2026-11-05T00:00:00Z", zones: { canonical_memory_id: "synthetic-memory", zone_schema_version: 1,
      path: { ingress_domain: "synthetic", stable_endpoint: "synthetic", activity_scope: "public-room" }, memory_type: "inbound.human_message",
      source_identity: { actor: { synthetic: true }, source: { synthetic: true }, identity_snapshot: {} },
      body_parts: [{ kind: "text", text: "pending" }], relations: [], memory_status: { state: "complete", objective_report: null } } };
  const context = { report: { initial_data_empty: true, identity, tasks: [], commands: [], bridge_commands: [] }, privateAuth: { passphrase: "synthetic-private-only" },
    persist: async () => {}, paths: { root: "unused-fixture" } };
  let framework = { revision: 0, join_connected_servers: false, group_require_trigger: true, group_regex_triggers: [] };
  let generation = 1, maintained = false, busySent = false;
  const calls = [], delays = [];
  const ports = {
    pause: async (ms) => delays.push(ms),
    governance: async () => ({ protected_actor_hint: { schema_version: 1, reauth_available: true, actor_person_id: "PID-native" } }),
    bridge: async () => ({ schema_version: "2.0", tasks: [], next_cursor: null }),
    front: async (path, body) => {
      calls.push({ path, body });
      if (path === "/api/llm/channels") return { channels: [{ enabled: true, api_key_present: false, credential_ref_present: false }],
        routes: [{ operations: ["chat"], selectable: enabled, activatable: enabled }] };
      if (path === "/api/settings") return { roles: { primary_chat: { enabled: false } } };
      if (path === "/api/module01/settings") return { personality_model: { binding: null } };
      if (path === "/api/health") return { hub: { accepting_events: true, active_runs: 0, queued_runs: 0, waiting_runs: 0, response_queue_size: 0 } };
      if (path === "/api/trace?limit=500") return { records: [{ category: "inbound_event", name: "inbound.event.received" }] };
      if (path === "/api/framework/settings") {
        if (body) framework = { ...framework, ...body, revision: framework.revision + 1 };
        return structuredClone(framework);
      }
      throw new Error("unexpected route");
    },
    call: async (name, command, payload) => {
      calls.push({ name, command, payload });
      if (command === "identity.auth_status") return { phase: "authenticated", ...identity };
      if (command === "beichen.runtime_status") return { phase: "normal_ready", worker_mode: "normal", person_id: identity.person_id, worker_generation: 1, identity_epoch: 2 };
      if (command === "llm.management.providers.snapshot") return { schema_version: "2.0", channels: [{ channel: { enabled: false } }] };
      if (command === "conversation.personal.invoke") {
        let data;
        if (payload.action === "personal.context") data = { workspace_id: identity.personal_workspace_id, binding_fence: "e".repeat(64), can_manage_groups: true, native_author: author };
        if (payload.action === "pdi.participants") data = { participants: [{ participant: { actor_kind: "ai", source_device_id: identity.device_id,
          source_workspace_id: identity.personal_workspace_id }, accepting: true }], next_cursor: null };
        if (payload.action === "pdi.directory") data = { public_conversation_id: "f".repeat(32) };
        if (payload.action === "pdi.publish") {
          const { body, mutation_id, conversation_id } = payload.arguments;
          target.zones.body_parts[0].text = body;
          data = { status: "published", mutation_id, message: { message_id: "1".repeat(32), body, mutation_id, conversation_id, author } };
        }
        return { content_id: payload.content_id, action: payload.action, data };
      }
      if (command === "xingshi.formal.business.query") return { records: [{ canonical_memory_id: target.canonical_memory_id }], truncated: false };
      if (command === "xingshi.formal.external_access.status") return { schema_version: 1, state: "available", runtime_generation: generation,
        person_id: identity.person_id, personal_workspace_id: identity.personal_workspace_id, lifecycle_token: "synthetic-token-not-secret" };
      if (command === "xingshi.manual.status") return { kind: "overview", tasks: Array.from({ length: 7 }, () => ({ active_run: null })) };
      if (command === "xingshi.formal.memory.maintenance.target") {
        if (busyRead && maintained && !busySent) { busySent = true; throw Object.assign(new Error("xingshi.formal.external_access_unknown"), { semantic: true }); }
        return structuredClone(target);
      }
      if (command === "xingshi.formal.memory.maintain") {
        if (failMaintain) { context.unknown = true; throw new Error("test.native_outcome_unknown"); }
        maintained = true; generation++;
        target.zones = structuredClone(payload.zones); target.modified_at = "2026-11-05T00:00:01Z";
        return { target: structuredClone(target), receipt: { canonical_memory_id: target.canonical_memory_id, workspace_id: target.workspace_id,
          action: "update", origin_kind: "human_revision", actor_person_id: "PID-native", reauth_receipt_id: "reauth-synthetic",
          candidate_sha256: "0".repeat(64), authentication_source: { kind: "native_identity_login_v1",
            formal_identity_person_id: identity.person_id, device_id: identity.device_id } } };
      }
      throw new Error("unexpected command");
    },
  };
  return { context, ports, calls, delays, target };
}

test("only opt-in dated driver stages are added; startup still dispatches no paid operation", () => {
  assert.equal(description().paid_operations_automatic_on_start, 0);
  assert.ok(description().stages.includes("memory-source"));
  assert.ok(description().stages.includes("memory-maintain"));
});

test("real runnable routes/roles are rejected while uncallable enabled templates are admitted", () => {
  const catalog = { channels: [{ enabled: true, api_key_present: false, credential_ref_present: false }],
    routes: [{ operations: ["chat"], selectable: false, activatable: false }] };
  const settings = { roles: { primary_chat: null } }, providers = { schema_version: "2.0", channels: [] }, module01 = { personality_model: { binding: null } };
  assert.equal(requireNoModelRoutes(catalog, settings, providers, module01).provider_calls_dispatched_by_stage, 0);
  assert.throws(() => requireNoModelRoutes({ ...catalog, routes: [{ operations: ["chat"], selectable: true, activatable: true }] }, settings, providers, module01), /runnable_chat_route/);
  assert.throws(() => requireNoModelRoutes(catalog, { roles: { primary_chat: { enabled: true } } }, providers, module01), /enabled_model_role/);
  assert.throws(() => requireNoModelRoutes(catalog, settings, { ...providers, channels: [{ channel: { enabled: true } }] }, module01), /enabled_workbench/);
  assert.throws(() => requireNoModelRoutes({ ...catalog, channels: [{ enabled: true }] }, settings, providers, module01), /hub_credential_or_unknown/);
  assert.throws(() => requireNoModelRoutes(catalog, settings, providers, { personality_model: { binding: { channel_id: "fake" } } }), /primary_model_binding/);
});

test("normal local public message and native reauthenticated maintenance are each submitted once", async () => {
  const f = fixture({ busyRead: true });
  await runMemoryStage(f.context, "memory-source", f.ports);
  const before = structuredClone(f.target);
  const result = await runMemoryStage(f.context, "memory-maintain", f.ports);
  assert.equal(result.wake_generation_after, result.wake_generation_before + 1);
  const onlyPath = structuredClone(f.target.zones); onlyPath.path.activity_scope = before.zones.path.activity_scope;
  assert.deepEqual(onlyPath, before.zones);
  assert.equal(f.calls.filter((call) => call.payload?.action === "pdi.publish").length, 1);
  assert.equal(f.calls.filter((call) => call.command === "xingshi.formal.memory.maintain").length, 1);
  assert.deepEqual(f.delays, [250]);
  assert.ok(!JSON.stringify(f.context.report).includes(f.context.privateAuth.passphrase));
  assert.ok(!JSON.stringify(f.context).includes("MEMORY_ACCEPT_20261105_"));
  await assert.rejects(runMemoryStage(f.context, "memory-maintain", f.ports), /stage_already_attempted_no_replay/);
});

test("enabled-model precondition dispatches no source settings or message", async () => {
  const f = fixture({ enabled: true });
  await assert.rejects(runMemoryStage(f.context, "memory-source", f.ports), /runnable_chat_route/);
  assert.equal(f.calls.filter((call) => call.body || call.payload?.effect === "mutation").length, 0);
});

test("maintenance cannot synthesize a source or reauthentication receipt", async () => {
  const f = fixture();
  await assert.rejects(runMemoryStage(f.context, "memory-maintain", f.ports), /real_source_stage_required/);
  assert.equal(f.calls.length, 0);
});

test("unknown native mutation is retained, holds writes and cannot be replayed", async () => {
  const f = fixture({ failMaintain: true });
  await runMemoryStage(f.context, "memory-source", f.ports);
  await assert.rejects(runMemoryStage(f.context, "memory-maintain", f.ports), /test.native_outcome_unknown/);
  assert.equal(f.context.ownerHold, true);
  assert.equal(f.context.report.memory_acceptance["memory-maintain"].status, "HOLD");
  await assert.rejects(runMemoryStage(f.context, "memory-maintain", f.ports), /stage_already_attempted_no_replay/);
  await assert.rejects(runMemoryStage(f.context, "memory-maintain-followup", f.ports), /followup_requires_proven_pre_mutation_failure/);
  assert.equal(f.calls.filter((call) => call.command === "xingshi.formal.memory.maintain").length, 1);
});

test("one explicit followup preserves a proven zero-write original failure and refuses a second followup", async () => {
  const f = fixture();
  f.context.report.memory_acceptance = { "memory-source": { status: "failed", attempt_started: true, mutation_started: false,
    failure_code: "isolated_memory.enabled_hub_channel_refused" } };
  await runMemoryStage(f.context, "memory-source-followup", f.ports);
  assert.equal(f.context.report.memory_acceptance["memory-source"].status, "failed");
  assert.equal(f.context.report.memory_acceptance["memory-source-followup"].status, "passed");
  await assert.rejects(runMemoryStage(f.context, "memory-source-followup", f.ports), /stage_already_attempted_no_replay/);
  assert.equal(f.calls.filter((call) => call.payload?.action === "pdi.publish").length, 1);
});

test("an unused task runtime is recorded as not started, never fabricated into an empty listing", async () => {
  const f = fixture();
  f.ports.bridge = async () => {
    f.context.report.bridge_commands.push({ operation: "tasks", outcome: "rejected", code: "llm.workbench.runtime_not_started", diagnostic: { stage: "server_rejection" } });
    throw Error("llm.workbench.runtime_not_started");
  };
  const observed = await observeUnusedWorkbench(f.context, f.ports);
  assert.equal(observed.status, "not_started");
  assert.equal(observed.complete_listing, false);
  assert.equal(observed.observed_rows, null);
});

test("unrelated runtime/transport failure cannot use the explicit not-started observation", async () => {
  const f = fixture();
  f.ports.bridge = async () => { throw Error("llm.workbench.runtime_not_started"); };
  await assert.rejects(observeUnusedWorkbench(f.context, f.ports), /workbench_observation_failed/);
});
