import assert from "node:assert/strict";
import { test } from "node:test";
import { invokeOwnerGovernance, loadNotebookModel, runOwnerStage } from "./isolated-owner-stages-20261104.mjs";

const clone = (value) => structuredClone(value);
const noteKeys = ["current_inner_state", "ideas_and_wishes", "temporary_memo", "self_reflection_reference", "interests_and_arrangements", "emotion_calibration"];

function fixture() {
  const password = "SYNTHETIC_PRIVATE_PASSWORD_20261104";
  const identity = { person_id: "a".repeat(64), device_id: "c".repeat(64), personal_workspace_id: "b".repeat(32), session_kind: "formal_device" };
  const persisted = [], calls = [], governanceCalls = [], events = [], mutations = [];
  const context = { report: { identity, tasks: [], commands: [] }, unknown: false, ownerHold: false, closed: false,
    persist: async () => { persisted.push(JSON.stringify(context.report)); } };
  Object.defineProperty(context, "privateAuth", { value: { passphrase: password }, enumerable: false });
  const state = { busy: false, workbenchTasks: [], restarted: false, neverReady: false, now: 0, actorAvailable: true, conflict: false,
    notes: noteKeys.map((field_key) => ({ field_key, display_name: field_key, content: "", reason: null, expression_scope: [], revision: 0, modified_at: null, modified_by: "seed" })),
    persona: { basic_persona_revision: "d".repeat(64), appearance: { ai_name: "Before", avatar_data_url: null }, time: { timezone: "UTC", now: "2026-11-04T00:00:00Z" },
      persona: { personality: "Synthetic baseline only", work_modes: [{ mode_id: 1, title: "Daily", prompt: "Synthetic mode" }], active_work_modes: { "other-synthetic-scope": 1 } } } };
  const hub = () => ({ accepting_events: true, active_runs: state.busy ? 1 : 0, queued_runs: 0, waiting_runs: 0, response_queue_size: 0 });
  const notes = () => ({ rows: clone(state.notes), total: 6, prompt: { content: "not exported" } });
  const ports = {
    async call(name, command, payload, options = {}) {
      calls.push({ name, command, payload, options }); events.push(command);
      if (!options.readonly) mutations.push(command);
      switch (command) {
        case "identity.auth_status": return { ...identity, phase: "authenticated" };
        case "beichen.runtime_status": return { person_id: identity.person_id, worker_mode: "normal", identity_epoch: 1,
          worker_generation: state.restarted ? 2 : 1, phase: state.restarted && state.neverReady ? "loading_normal" : "normal_ready" };
        case "notebook.inspect": return { store_version: 2, scope_token: { owner_person_id: identity.person_id, workspace_id: identity.personal_workspace_id, auth_epoch: "scope-not-to-export" } };
        case "notebook.commit": {
          assert.equal(payload.expected_revision, null); assert.equal(payload.draft_id, null); assert.equal(payload.draft_generation, null);
          state.saved = { document: { ...clone(payload.document), revision: 1, updatedAt: "2026-11-04T00:00:01.000Z" },
            receipt: { document_id: payload.document_id, operation_id: payload.operation_id, revision: 1, updated_at: "2026-11-04T00:00:01.000Z" } };
          return clone(state.saved);
        }
        case "notebook.get": assert.equal(payload.document_id, state.saved.document.id); return clone(state.saved.document);
        case "notebook.operation_get": assert.equal(payload.operation_id, state.saved.receipt.operation_id); return clone(state.saved);
        case "xingshi.formal.notebook.read": return notes();
        case "xingshi.formal.notebook.save": {
          assert.equal(payload.password, password);
          assert.equal(payload.reason, null, "Only emotion_calibration accepts a reason in the native save contract");
          const row = state.notes.find((item) => item.field_key === "temporary_memo");
          assert.equal(payload.expected_revision, row.revision);
          if (state.conflict) throw Object.assign(new Error("notebook.active_note_revision_conflict"), { semantic: true });
          row.content = payload.content; row.reason = payload.reason; row.revision++; row.modified_by = "PID_TEST_ROOT"; row.modified_at = "2026-11-04T00:00:02Z";
          return { result: { ...notes(), applied: true, row: clone(row) }, candidate_sha256: "e".repeat(64), reauth_receipt_id: "receipt-native-note",
            authentication_source: { kind: "native_identity_login_v1", formal_identity_person_id: identity.person_id, device_id: identity.device_id,
              identity_public_key: "not-to-export", native_epoch: "not-to-export" } };
        }
        case "beichen.restart": assert.deepEqual(payload, { mode: "normal" }); state.restarted = true; return { operating_system_pid: 12002 };
        case "beichen.settings.work_mode.read": return { scope_key: "desktop-synthetic", target_work_mode_id: 1 };
        default: throw new Error(`Unexpected offline native command ${command}`);
      }
    },
    async front(path) {
      events.push(`GET ${path}`);
      if (path === "/api/health") return { hub: hub() };
      if (path === "/api/hub/settings?include_prompt_preview=false") return clone(state.persona);
      throw new Error("Unexpected offline frontend route");
    },
    async bridge(operation, args) {
      assert.equal(operation, "tasks"); assert.deepEqual(args, ["--limit", "50"]);
      return { schema_version: "2.0", tasks: state.workbenchTasks, next_cursor: null };
    },
    async governance(action, payload, options = {}) {
      governanceCalls.push({ action, payload, options }); events.push(action);
      if (action === "tool_approval_settings") return Object.hasOwn(state, "authorization") ? clone(state.authorization)
        : { protected_actor_hint: { schema_version: 1, actor_person_id: "PID_TEST_ROOT", reauth_available: state.actorAvailable } };
      if (action === "proposal_create") {
        state.basic = clone(payload.basic_persona);
        assert.equal(payload.kind, "persona_update"); assert.equal("display_name" in state.basic.appearance, false);
        state.proposal = { proposal_id: "proposal-synthetic", kind: "persona_update", state: "pending", candidate_sha256: "f".repeat(64),
          candidate_byte_length: 500, base_revision: state.persona.basic_persona_revision, governance_revision: 3 };
        return clone(state.proposal);
      }
      if (action === "credential_override_adopt") {
        assert.equal(payload.voter_person_id, "PID_TEST_ROOT"); assert.notEqual(payload.voter_person_id, identity.person_id); assert.equal(payload.password, password);
        assert.equal(payload.proposal_id, state.proposal.proposal_id);
        state.proposal.state = "applied"; state.proposal.governance_revision++;
        state.persona.appearance.ai_name = state.basic.appearance.ai_name;
        state.persona.persona.active_work_modes[state.basic.work_mode_selection.scope_key] = state.basic.work_mode_selection.mode_id;
        state.persona.basic_persona_revision = "9".repeat(64); return clone(state.proposal);
      }
      if (action === "proposal_get") {
        assert.equal(payload.proposal_id, state.proposal.proposal_id);
        const { expected_base_revision: _revision, ...basic } = state.basic;
        return { proposal: clone(state.proposal), candidate_content: { schema_version: "2.0", ...clone(basic) }, failure_code: null };
      }
      throw new Error("Unexpected offline governance action");
    },
    async reacquireFrontend() { events.push("native_frontend_grant_reacquired"); assert.equal(state.restarted, true); return { native_embed_grant_observed: true, health: { hub: hub() } }; },
    now: () => state.now,
    pause: async (ms) => { state.now += ms; },
  };
  return { context, ports, state, calls, events, mutations, governanceCalls, persisted, password };
}

test("Notebook uses real newDocument and original inspect/commit/get/operation_get only", async () => {
  const f = fixture();
  const result = await runOwnerStage(f.context, "notebook-owner", f.ports);
  assert.equal(result.saved_and_read_back, true); assert.equal(result.app_reopen_claimed, false);
  assert.deepEqual(f.mutations, ["notebook.commit"]);
  assert.deepEqual(f.calls.filter((call) => call.command.startsWith("notebook.")).map((call) => call.command),
    ["notebook.inspect", "notebook.commit", "notebook.get", "notebook.operation_get"]);
  (await loadNotebookModel()).validateDocument(f.state.saved.document);
  assert.equal(f.context.report.owner_acceptance["notebook-owner"].status, "passed");
  assert.equal(JSON.stringify(f.context.report).includes("scope-not-to-export"), false);
  await assert.rejects(runOwnerStage(f.context, "notebook-owner", f.ports), /already_attempted_no_replay/);
});

test("active-note password/CAS save survives one normal worker restart and fresh frontend grant", async () => {
  const f = fixture(); const before = clone(f.state.notes);
  f.context.report.restrictions = { auth_bypass: false };
  f.state.authorization = { protected_actor_hint: { schema_version: 1, reauth_available: true, actor_person_id: "x".repeat(512) } };
  const result = await runOwnerStage(f.context, "active-note-restart", f.ports);
  assert.equal(result.value_and_revision_preserved, true); assert.equal(result.revision, 1);
  assert.deepEqual(f.governanceCalls, [{ action: "tool_approval_settings", payload: undefined, options: { readonly: true } }]);
  assert.ok(f.events.indexOf("tool_approval_settings") < f.events.indexOf("xingshi.formal.notebook.read"));
  assert.deepEqual(f.mutations, ["xingshi.formal.notebook.save", "beichen.restart"]);
  assert.deepEqual(Object.keys(f.calls.find((call) => call.command === "xingshi.formal.notebook.save").payload).sort(),
    ["content", "expected_revision", "field_key", "password", "reason"]);
  assert.equal(f.events.filter((name) => name === "beichen.restart").length, 1);
  assert.ok(f.events.indexOf("native_frontend_grant_reacquired") > f.events.indexOf("beichen.restart"));
  assert.equal(f.calls.at(-1).command, "xingshi.formal.notebook.read");
  assert.deepEqual(f.state.notes.filter((row) => row.field_key !== "temporary_memo"), before.filter((row) => row.field_key !== "temporary_memo"));
  const record = f.context.report.owner_acceptance["active-note-restart"];
  assert.deepEqual(record.reauthentication_eligibility, { source: "governance_tool_approval_settings", schema_version: 1,
    reauth_available: true, actor_hint_valid: true });
  assert.equal(record.worker_generation_before, 1); assert.equal(record.worker_generation_after, 2);
  assert.equal(record.save_receipt.authentication_source_kind, "native_identity_login_v1");
  assert.equal(f.persisted.some((text) => text.includes(f.password) || text.includes("not-to-export") || text.includes("x".repeat(512))), false);
  assert.equal(Object.keys(f.context).includes("privateAuth"), false);
  assert.deepEqual(f.context.report.restrictions, { auth_bypass: false });
  assert.equal(f.context.unknown, false); assert.equal(f.context.ownerHold, false);
  const callsBeforeReplay = f.calls.length, governanceCallsBeforeReplay = f.governanceCalls.length;
  await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /owner_mutation_already_attempted_no_replay/);
  assert.equal(f.calls.length, callsBeforeReplay); assert.equal(f.governanceCalls.length, governanceCallsBeforeReplay);
  assert.deepEqual(f.mutations, ["xingshi.formal.notebook.save", "beichen.restart"]);
});

test("active-note waits only for correlated busy reads before/after one save and restart", async () => {
  const f = fixture(), original = f.ports.call, attempts = { before_save: 0, after_save: 0, after_restart: 0 };
  f.ports.call = async (name, command, payload, options) => {
    if (command === "xingshi.formal.notebook.read") {
      const phase = f.state.restarted ? "after_restart" : f.state.notes[2].revision > 0 ? "after_save" : "before_save";
      if (++attempts[phase] <= 2) {
        f.context.report.commands.push({ command, outcome: "rejected", stage: "submitted", code: "beichen.operation_busy" });
        throw Object.assign(new Error(`${command}: beichen.operation_busy`), { semantic: true, commandBindingValid: false });
      }
    }
    return original(name, command, payload, options);
  };
  const result = await runOwnerStage(f.context, "active-note-restart", f.ports);
  assert.equal(result.value_and_revision_preserved, true);
  assert.deepEqual(attempts, { before_save: 3, after_save: 3, after_restart: 3 });
  assert.deepEqual(f.mutations, ["xingshi.formal.notebook.save", "beichen.restart"]);
  assert.equal(f.state.now, 2250);
  const reads = f.context.report.owner_acceptance["active-note-restart"].notebook_reads;
  assert.equal(reads.filter(row => row.outcome === "known_busy").length, 6);
  assert.equal(reads.filter(row => row.outcome === "succeeded").length, 3);
  assert.equal(f.context.unknown, false); assert.equal(f.context.ownerHold, false);
});

test("active-note exhausted post-save busy preserves the one receipt and never restarts or saves again", async () => {
  const f = fixture(), original = f.ports.call; let rejectedReads = 0;
  f.ports.call = async (name, command, payload, options) => {
    if (command === "xingshi.formal.notebook.read" && f.state.notes[2].revision === 1) {
      rejectedReads++;
      f.context.report.commands.push({ command, outcome: "rejected", stage: "submitted", code: "beichen.operation_busy" });
      throw Object.assign(new Error(`${command}: beichen.operation_busy`), { semantic: true, commandBindingValid: false });
    }
    return original(name, command, payload, options);
  };
  await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /beichen.operation_busy/);
  assert.equal(rejectedReads, 3); assert.equal(f.state.now, 750);
  assert.deepEqual(f.mutations, ["xingshi.formal.notebook.save"]);
  const record = f.context.report.owner_acceptance["active-note-restart"];
  assert.equal(record.phase, "note_save_acknowledged"); assert.equal(record.save_receipt.revision, 1);
  assert.equal(record.failure_code, "beichen.operation_busy"); assert.equal(f.context.ownerHold, true);
  await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /already_attempted_no_replay/);
  assert.deepEqual(f.mutations, ["xingshi.formal.notebook.save"]);
});

test("active-note never retries unknown, unbound, late, timed-out or other read failures", async () => {
  const variants = [
    { semantic: false }, { commandBindingValid: true }, { row: { command: "different.command" } },
    { row: { code: "identity.authentication_required" } }, { row: { late_result: {} } },
    { row: { timed_out: true } }, { row: { timeout: true } }, { row: { stage: "completed" } },
    { noRow: true }, { extraRow: true }, { message: "untrusted beichen.operation_busy" },
  ];
  for (const variant of variants) {
    const f = fixture(), original = f.ports.call; let reads = 0;
    f.ports.call = async (name, command, payload, options) => {
      if (command !== "xingshi.formal.notebook.read") return original(name, command, payload, options);
      reads++;
      if (!variant.noRow) f.context.report.commands.push({ command, outcome: "rejected", stage: "submitted", code: "beichen.operation_busy", ...variant.row });
      if (variant.extraRow) f.context.report.commands.push({ command: "other" });
      throw Object.assign(new Error(variant.message ?? `${command}: beichen.operation_busy`),
        { semantic: true, commandBindingValid: false, ...Object.fromEntries(Object.entries(variant).filter(([key]) => ["semantic", "commandBindingValid"].includes(key))) });
    };
    await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports));
    assert.equal(reads, 1); assert.equal(f.state.now, 0); assert.deepEqual(f.mutations, []);
  }
});

test("active-note busy retry stops if the original owner or runtime generation changed", async () => {
  for (const change of ["owner", "generation"]) {
    const f = fixture(), original = f.ports.call; let busyObserved = false, reads = 0;
    f.ports.call = async (name, command, payload, options) => {
      if (command === "xingshi.formal.notebook.read") {
        reads++; busyObserved = true;
        f.context.report.commands.push({ command, outcome: "rejected", stage: "submitted", code: "beichen.operation_busy" });
        throw Object.assign(new Error(`${command}: beichen.operation_busy`), { semantic: true, commandBindingValid: false });
      }
      const value = await original(name, command, payload, options);
      if (busyObserved && change === "owner" && command === "identity.auth_status") value.person_id = "f".repeat(64);
      if (busyObserved && change === "generation" && command === "beichen.runtime_status") value.worker_generation++;
      return value;
    };
    await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /owner_identity_changed|active_note_read_scope_changed/);
    assert.equal(reads, 1); assert.equal(f.state.now, 250); assert.deepEqual(f.mutations, []);
  }
});

test("active-note normal UI eligibility rejects unavailable, missing or malformed hints before password, save or restart", async () => {
  const valid = { schema_version: 1, actor_person_id: "PID_TEST_ROOT", reauth_available: true };
  const cases = [
    ["normal UI unavailable", { protected_actor_hint: { schema_version: 1, actor_person_id: null, reauth_available: false } }],
    ["reauth unavailable", { protected_actor_hint: { ...valid, reauth_available: false } }],
    ["missing response", undefined], ["null response", null], ["missing hint", {}],
    ["null hint", { protected_actor_hint: null }],
    ["missing schema", { protected_actor_hint: { actor_person_id: valid.actor_person_id, reauth_available: true } }],
    ["wrong schema", { protected_actor_hint: { ...valid, schema_version: "1" } }],
    ["missing availability", { protected_actor_hint: { schema_version: 1, actor_person_id: valid.actor_person_id } }],
    ["truthy availability", { protected_actor_hint: { ...valid, reauth_available: "true" } }],
    ["missing actor", { protected_actor_hint: { schema_version: 1, reauth_available: true } }],
    ["non-string actor", { protected_actor_hint: { ...valid, actor_person_id: 42 } }],
    ["empty actor", { protected_actor_hint: { ...valid, actor_person_id: "" } }],
    ["oversized actor", { protected_actor_hint: { ...valid, actor_person_id: "x".repeat(513) } }],
  ];
  for (const [label, authorization] of cases) {
    const f = fixture(); f.state.authorization = authorization;
    f.context.report.restrictions = { auth_bypass: false };
    f.context.report.status = "ready";
    let passwordReads = 0;
    Object.defineProperty(f.context.privateAuth, "passphrase", { get: () => { passwordReads++; return f.password; } });
    await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /normal_bound_governance_reauthentication_unavailable/, label);
    assert.deepEqual(f.governanceCalls, [{ action: "tool_approval_settings", payload: undefined, options: { readonly: true } }], label);
    assert.deepEqual(f.mutations, [], label); assert.equal(passwordReads, 0, label);
    assert.equal(f.calls.some((call) => call.command.startsWith("xingshi.formal.notebook.") || call.command === "beichen.restart"), false, label);
    const record = f.context.report.owner_acceptance["active-note-restart"];
    assert.equal(record.mutation_started, false, label); assert.equal(record.phase, "preconditions", label);
    assert.equal(record.status, "failed", label); assert.equal(record.new_business_writes_held_for_review, undefined, label);
    assert.equal(typeof record.reauthentication_eligibility.actor_hint_valid, "boolean", label);
    assert.equal(f.persisted.some((text) => text.includes(f.password) || text.includes(valid.actor_person_id) || text.includes("x".repeat(513))), false, label);
    assert.equal(f.context.unknown, false, label); assert.equal(f.context.ownerHold, false, label);
    assert.equal(f.context.report.status, "ready", label); assert.deepEqual(f.context.report.restrictions, { auth_bypass: false }, label);
  }
});

test("an available normal governance hint never overrides an existing active-note hold", async () => {
  for (const condition of ["unknown", "ownerHold"]) {
    const f = fixture(); f.context[condition] = true;
    f.context.report.status = "HOLD"; f.context.report.restrictions = { auth_bypass: false };
    await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /normal_known_owner_required/);
    assert.equal(f.context[condition], true); assert.equal(f.context.report.status, "HOLD");
    assert.deepEqual(f.context.report.restrictions, { auth_bypass: false });
    assert.equal(f.calls.length, 0); assert.deepEqual(f.governanceCalls, []); assert.deepEqual(f.mutations, []);
    assert.equal(f.context.report.owner_acceptance["active-note-restart"].mutation_started, false);
  }
});

test("governed AI-name update uses bound actor, real proposal chain and preserves other fields", async () => {
  const f = fixture(); const before = clone(f.state.persona);
  const result = await runOwnerStage(f.context, "persona-name", f.ports);
  assert.equal(result.proposal_state, "applied"); assert.equal(result.only_requested_change, "appearance.ai_name");
  assert.deepEqual(f.governanceCalls.map((call) => call.action), ["tool_approval_settings", "proposal_create", "credential_override_adopt", "proposal_get"]);
  assert.deepEqual(f.state.persona.persona.work_modes, before.persona.work_modes);
  assert.equal(f.state.persona.persona.personality, before.persona.personality);
  assert.equal(f.state.persona.appearance.avatar_data_url, before.appearance.avatar_data_url);
  assert.equal(f.persisted.some((text) => text.includes(f.password) || text.includes("Synthetic baseline only")), false);
  assert.equal(f.context.report.owner_acceptance["persona-name"].direct_hub_settings_write_performed, false);
});

test("busy hub or active workbench task rejects before any owner mutation", async () => {
  for (const condition of ["hub", "workbench"]) {
    const f = fixture(); if (condition === "hub") f.state.busy = true; else f.state.workbenchTasks = [{ lifecycle_state: "active" }];
    await assert.rejects(runOwnerStage(f.context, "notebook-owner", f.ports), /hub_not_explicitly_idle|workbench_nonterminal_task/);
    assert.deepEqual(f.mutations, []); assert.equal(f.context.report.owner_acceptance["notebook-owner"].mutation_started, false);
  }
});

test("unknown writes and unsettled conversations never reach owner APIs", async () => {
  for (const condition of ["unknown", "conversation"]) {
    const f = fixture(); if (condition === "unknown") f.context.unknown = true; else f.context.report.tasks.push({ stage: "accepted" });
    await assert.rejects(runOwnerStage(f.context, "notebook-owner", f.ports), /normal_known_owner_required|unsettled_conversation/);
    assert.equal(f.calls.length, 0); assert.deepEqual(f.mutations, []);
  }
});

test("note CAS rejection stops before restart and holds further business writes", async () => {
  const f = fixture(); f.state.conflict = true;
  await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /revision_conflict/);
  assert.deepEqual(f.mutations, ["xingshi.formal.notebook.save"]);
  assert.equal(f.context.ownerHold, true);
  assert.equal(f.context.report.owner_acceptance["active-note-restart"].failure_code, "notebook.active_note_revision_conflict");
});

test("normal readiness wait is bounded and never redispatches restart", async () => {
  const f = fixture(); f.state.neverReady = true;
  await assert.rejects(runOwnerStage(f.context, "active-note-restart", f.ports), /new_normal_worker_not_observed/);
  assert.equal(f.calls.filter((call) => call.command === "beichen.restart").length, 1);
  assert.ok(f.context.report.owner_acceptance["active-note-restart"].restart_observations.length <= 45);
  assert.equal(f.context.ownerHold, true);
});

test("unavailable governance reauthentication is an explicit missing condition, not an invented actor", async () => {
  const f = fixture(); f.state.actorAvailable = false;
  await assert.rejects(runOwnerStage(f.context, "persona-name", f.ports), /normal_bound_governance_reauthentication_unavailable/);
  assert.deepEqual(f.governanceCalls.map((call) => call.action), ["tool_approval_settings"]);
  assert.equal(f.context.report.owner_acceptance["persona-name"].mutation_started, false);
});

test("raw governance adapter retains metadata only and uses existing raw Tauri command shape", async () => {
  const f = fixture(); let received;
  f.context.peer = { page: { evaluate: async (_function, args) => { received = args; return { result: { proposal_id: "proposal-native", state: "applied" } }; } } };
  const reply = await invokeOwnerGovernance(f.context, "credential_override_adopt", { voter_person_id: "PID_TEST_ROOT", password: f.password, proposal_id: "proposal-native" });
  assert.equal(reply.state, "applied"); assert.equal(received.command, "governance_credential_override_adopt");
  assert.equal(received.payload.password, f.password);
  assert.equal(JSON.stringify(f.context.report).includes(f.password), false);
  assert.equal(f.context.report.owner_governance_commands[0].protocol, "existing_raw_tauri_governance_request");
});

test("unknown governance outcome is not replayed and only late result metadata is retained", async () => {
  const f = fixture(); let release, submissions = 0;
  f.context.peer = { page: { evaluate: () => { submissions++; return new Promise((done) => { release = done; }); } } };
  await assert.rejects(invokeOwnerGovernance(f.context, "proposal_create", { kind: "persona_update" }, { timeoutMs: 5 }), /outcome_unknown_no_replay/);
  assert.equal(f.context.unknown, true); assert.equal(submissions, 1);
  release({ result: { proposal_id: "not-exported", personality: "PRIVATE_BODY_NOT_EXPORTED" } });
  await new Promise((done) => setImmediate(done));
  assert.ok(f.context.report.owner_governance_commands[0].late_result);
  assert.equal(JSON.stringify(f.context.report).includes("PRIVATE_BODY_NOT_EXPORTED"), false);
  await assert.rejects(invokeOwnerGovernance(f.context, "proposal_create", {}), /governance_call_not_safe/);
  assert.equal(submissions, 1);
});
