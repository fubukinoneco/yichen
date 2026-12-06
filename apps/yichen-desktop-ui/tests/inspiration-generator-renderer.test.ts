import assert from "node:assert/strict";
import test from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { InspirationGeneratorController } from "../../../components/system/yichen.inspiration_generator/frontend/controller.js";
import { DurableInspirationSession, type SharedInspirationDraft } from "../../../components/system/yichen.inspiration_generator/frontend/durable-session.js";
import type { WorkbenchTaskPort } from "../../../components/system/yichen.inspiration_generator/frontend/host-ports.js";
import { componentRenderers as inspirationRenderers } from "../../../components/system/yichen.inspiration_generator/frontend/index.js";
import { createInitializationSingleflight } from "../../../components/system/yichen.inspiration_generator/frontend/inspiration-generator-renderer.js";
import type { ComponentSnapshot } from "../../../components/system/yichen.inspiration_generator/frontend/model.js";
import { DEFAULT_INSPIRATION_TEMPLATE } from "../../../components/system/yichen.inspiration_generator/frontend/template-model.js";
import { componentRenderers as researchRenderers } from "../../../components/system/yichen.research_reader/frontend/index.js";
import type { ComponentAuthorRendererProps, ComponentRendererProps, InspirationSessionPort } from "../src/components/component-authoring-api.js";
import { acquireComponentInstanceService } from "../src/components/component-instance-resource-owner.js";
import { resolveComponentRenderer } from "../src/components/component-renderer-registry.js";

test("only the local built-in Inspiration renderer receives its fixed instance and projection port", async (context) => {
  const inspirationId = "renderer.yichen_inspiration_generator_main";
  const researchId = "renderer.yichen_research_reader_main";
  const received: ComponentAuthorRendererProps[] = [];
  const capture = (props: ComponentAuthorRendererProps) => { received.push(props); return null; };
  context.mock.method(inspirationRenderers, inspirationId, async () => ({ default: capture }));
  context.mock.method(researchRenderers, researchId, async () => ({ default: capture }));

  const inspiration = await resolveComponentRenderer(inspirationId)?.load();
  const research = await resolveComponentRenderer(researchId)?.load();
  assert.ok(inspiration && research);
  const props: ComponentRendererProps = {
    instanceId: "instance:inspiration:primary",
    viewportStyleId: "style:test",
    businessObjectRef: null,
    workspaceId: "workspace:test",
    presentation: {
      hostKind: "window",
      appContentFullscreen: false,
      setAppContentFullscreen: async () => {},
      isDisplayFullscreen: () => false,
      setDisplayFullscreen: async () => {},
      subscribeDisplayFullscreen: () => () => {},
    },
    onActivitySelectionChange: () => {},
  };
  renderToStaticMarkup(createElement(inspiration.default, props));
  renderToStaticMarkup(createElement(inspiration.default, {
    ...props, instanceId: "instance:inspiration:secondary",
    auxiliaryProjection: { id: "original-projection", requireCurrent: async () => "original-proof" },
  }));
  renderToStaticMarkup(createElement(research.default, props));
  assert.throws(() => renderToStaticMarkup(createElement(inspiration.default, {
    ...props, instanceId: "network-instance-inspiration-test",
  })), /component\.renderer_load_failed/u);
  assert.equal(received.length, 3);
  const [primary, auxiliary, other] = received;
  assert.ok(primary?.inspirationSession && auxiliary?.inspirationSession && other);
  assert.equal(Object.hasOwn(other, "inspirationSession"), false);
  assert.equal(Object.hasOwn(auxiliary.runtime, "inspirationSession"), false);

  const calls: unknown[] = [];
  const savedWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: { __TAURI_INTERNALS__: { invoke: (name: string, { request }: { request: { command: string; payload: unknown } }) => {
      calls.push({ name, command: request.command, payload: request.payload });
      return Promise.resolve({ ...request, outcome: { status: "succeeded", data: null } });
    } } },
  });
  context.after(() => {
    if (savedWindow) Object.defineProperty(globalThis, "window", savedWindow);
    else Reflect.deleteProperty(globalThis, "window");
  });

  await primary.inspirationSession().claim();
  const ownerPort = Reflect.apply(auxiliary.inspirationSession, null, ["foreign-instance"]) as ReturnType<typeof auxiliary.inspirationSession>;
  await Reflect.apply(ownerPort.claim, null, ["foreign-projection"]);
  await Reflect.apply(ownerPort.recover, null, ["native-claim", "foreign-worker"]);
  await ownerPort.mutate("native-claim", { kind: "draft", expected_draft_revision: 3, draft: {} }, "original-proof");
  assert.deepEqual(calls, [
    { name: "inspiration_session", command: "component.inspiration.session",
      payload: { instance_id: "instance:inspiration:primary", action: { kind: "claim", projection: null } } },
    { name: "inspiration_session", command: "component.inspiration.session",
      payload: { instance_id: "instance:inspiration:secondary", action: { kind: "claim", projection: "original-projection" } } },
    { name: "inspiration_session", command: "component.inspiration.session",
      payload: { instance_id: "instance:inspiration:secondary", action: { kind: "recover", claim: "native-claim" } } },
    { name: "inspiration_session", command: "component.inspiration.session", payload: {
      instance_id: "instance:inspiration:secondary", action: {
        kind: "mutate", claim: "native-claim", mutation: { kind: "draft", expected_draft_revision: 3, draft: {} },
        projection_proof: "original-proof",
      },
    } },
  ]);
});

test("closing during a native claim returns it before reopening the same component instance", async () => {
  type Port = InspirationSessionPort<SharedInspirationDraft, ComponentSnapshot>;
  let allowClaim!: () => void;
  let releaseStarted!: () => void;
  let allowRelease!: () => void;
  const claimGate = new Promise<void>((resolve) => { allowClaim = resolve; });
  const releaseObserved = new Promise<void>((resolve) => { releaseStarted = resolve; });
  const releaseGate = new Promise<void>((resolve) => { allowRelease = resolve; });
  const document = { revision: 0, draft_revision: 0, result_revision: 0, draft: null, result: null,
    pending: null, last_ack: null, last_unconfirmed: null };
  let claims = 0;
  let owned: string | null = null;
  const releases: string[] = [];
  const unexpected = async (): Promise<never> => { throw new Error("unexpected business operation"); };
  const original: WorkbenchTaskPort = { taskSubmit: unexpected, taskGet: unexpected, taskCancel: unexpected,
    terminalReportPull: unexpected, terminalReportAck: unexpected };
  const port: Port = {
    async claim() {
      claims += 1;
      if (claims === 1) await claimGate;
      assert.equal(owned, null);
      owned = `native-claim-${claims}`;
      return { claim: owned, document };
    },
    async release(claim) {
      assert.equal(owned, claim);
      releases.push(claim);
      if (releases.length === 1) {
        releaseStarted();
        await releaseGate;
      }
      owned = null;
      return null;
    },
    admission: unexpected, mutate: unexpected, read: unexpected, recover: unexpected, submit: unexpected,
  };
  const acquire = () => acquireComponentInstanceService(
    "yichen.inspiration_generator", "instance:late-claim-test", "test.inspiration_late_claim", () => {
      const session = new DurableInspirationSession(original, port);
      return { value: session, dispose: () => session.release() };
    },
  );

  const first = acquire();
  const initializing = assert.rejects(first.value.initialize(), /inspiration_execution_not_owned/u);
  first.release();
  await Promise.resolve();
  assert.throws(acquire, /dispose_in_progress/u);
  const releasing = first.value.release();
  assert.strictEqual(first.value.release(), releasing);
  assert.deepEqual(releases, []);
  allowClaim();
  await initializing;
  await releaseObserved;
  assert.deepEqual(releases, ["native-claim-1"]);
  assert.throws(() => first.value.snapshot(), /inspiration_execution_not_owned/u);
  assert.throws(acquire, /dispose_in_progress/u);
  allowRelease();
  await releasing;

  const reopened = acquire();
  assert.strictEqual(await reopened.value.initialize(), document);
  reopened.release();
  await reopened.value.release();
  assert.equal(claims, 2);
  assert.deepEqual(releases, ["native-claim-1", "native-claim-2"]);
});

type DurablePort = InspirationSessionPort<SharedInspirationDraft, ComponentSnapshot>;
type DurableState = Awaited<ReturnType<DurablePort["read"]>>;

function recoverFixture(ack: boolean, replacement: boolean | null, committedAfterRecovery = false) {
  const template = DEFAULT_INSPIRATION_TEMPLATE;
  const executionRef = `task:${"d".repeat(64)}`;
  const reportRef = `terminal-report:${"e".repeat(64)}`;
  const ackKey = `ack:${"e".repeat(64)}`;
  const originalKey = "original-generation";
  const result: ComponentSnapshot = {
    template, extra_prompt: { parts: [] }, rounds_input: 1, active_execution_ref: committedAfterRecovery ? null : executionRef,
    delivery_timing: null, reattach_required_asset_ids: [],
    session: { schema_version: "1", generation_session_id: "session-1", template,
      extra_prompt: { parts: [] }, target_rounds: 1, phase: committedAfterRecovery ? "completed" : "generating", stop_requested: false,
      cache_limit_reached: false, created_at: "2026-11-14T00:00:00.000Z", updated_at: "2026-11-14T00:00:00.000Z",
      rounds: [{ round_id: "round-1", round_index: 1, status: "accepted", attempt_history: [],
        rejected_rows: [], candidate_revisions: {}, rows: [{ round_id: "round-1", round_index: 1,
          row_entry_id: "saving-row", candidate_revision: 0,
          status: "valid", values: { idea: "already persisted business" }, combined_text: "already persisted business" }],
        attempts: [{ attempt_index: 1, kind: "generation", external_task_ref: originalKey, execution_ref: executionRef,
          business_object_id: "row:round-1:saving-row:0", source_revision: 1, status: ack ? "succeeded" : "pending" }],
      }],
    },
  };
  let state: DurableState = { revision: 4, result_revision: 1, draft_revision: 0, draft: null, result,
    pending: ack ? null : { caller_key: originalKey, execution_ref: executionRef, started: true, rejected: false },
    last_ack: ack ? { caller_key: ackKey, report_ref: reportRef, disposition: "accepted", reason: null, confirmed: false } : null,
    last_unconfirmed: null };
  const calls: string[] = [];
  const unexpected = async (): Promise<never> => { throw new Error("unexpected Workbench operation"); };
  const original: WorkbenchTaskPort = { taskSubmit: unexpected, taskGet: unexpected, taskCancel: unexpected,
    terminalReportPull: unexpected,
    async terminalReportAck(request) {
      assert.equal(replacement, false);
      assert.deepEqual(request, { caller_idempotency_key: ackKey, report_ref: reportRef, disposition: "accepted" });
      calls.push("ack");
      assert.ok(state.last_ack);
      state = { ...state, revision: state.revision + 1, last_ack: { ...state.last_ack, confirmed: true } };
      return { schema_version: "2.0", operation: "llm.task.terminal-report.ack.result", acknowledged: true,
        caller_idempotency_key: ackKey, report_ref: reportRef, disposition: "accepted", acknowledged_at_unix_ms: 1, error: null };
    },
  };
  const port: DurablePort = {
    async read() { return state; },
    async claim() { return { claim: "exact-owner", document: state }; },
    async recover(claim) {
      assert.equal(claim, "exact-owner");
      calls.push("native_recover");
      if (replacement === null) throw new Error("llm.workbench.runtime_unavailable");
      if (replacement) {
        state = { ...state, revision: state.revision + 1, pending: null, last_ack: null,
          last_unconfirmed: { caller_key: ack ? ackKey : originalKey, execution_ref: executionRef,
            report_ref: ack ? reportRef : null, reason: "worker_replaced" } };
      }
      return state;
    },
    release: unexpected, admission: unexpected, mutate: unexpected, submit: unexpected,
  };
  const durable = new DurableInspirationSession(original, port);
  const controller = new InspirationGeneratorController({ template, workbench: durable.workbench, createRequestId: () => "unexpected" });
  return { result, calls, controller, durable, settle: () => durable.settleLocalOperation(controller, unexpected) };
}

test("a native worker replacement never reads, cancels, replays or acknowledges the old Task", async () => {
  for (const scenario of ["pending", "committed", "committed-after-recovery"] as const) {
    const ack = scenario !== "pending";
    const fixture = recoverFixture(ack, true, scenario === "committed-after-recovery");
    await fixture.durable.initialize();
    fixture.controller.restore(fixture.result);
    await fixture.settle();
    assert.deepEqual(fixture.calls, ["native_recover"]);
    const state = fixture.durable.snapshot();
    assert.equal(state.pending, null);
    assert.equal(state.last_ack, null);
    assert.equal(state.last_unconfirmed?.reason, "worker_replaced");
    const projected = fixture.controller.getSnapshot().session;
    assert.equal(projected?.phase, scenario === "committed-after-recovery" ? "completed" : "results");
    if (ack) assert.match(projected?.last_error ?? "", /签收未确认/u);
    assert.deepEqual(projected?.rounds.at(0)?.rows, fixture.result.session?.rounds.at(0)?.rows);
    assert.equal(projected?.rounds.at(0)?.attempts.at(0)?.status, ack ? "succeeded" : "interrupted");
  }
});

test("a live same-worker reopen confirms the original Ack only after native recovery", async () => {
  const fixture = recoverFixture(true, false);
  await fixture.durable.initialize();
  await fixture.settle();
  assert.deepEqual(fixture.calls, ["native_recover", "ack"]);
  assert.equal(fixture.durable.snapshot().last_ack?.confirmed, true);
});

test("an unavailable worker leaves the original attempt unsettled without any Workbench replay", async () => {
  const fixture = recoverFixture(false, null);
  const original = await fixture.durable.initialize();
  await assert.rejects(fixture.settle(), /llm\.workbench\.runtime_unavailable/u);
  assert.deepEqual(fixture.calls, ["native_recover"]);
  assert.strictEqual(fixture.durable.snapshot(), original);
  assert.equal(original.pending?.started, true);
  assert.equal(original.last_unconfirmed, null);
});

test("initialization shares concurrent work, releases a rejected attempt, and retains success", async () => {
  let calls = 0;
  const firstFailure = new Error("first initialization failed");
  let resolveRetry!: () => void;
  const retry = new Promise<void>((resolve) => {
    resolveRetry = resolve;
  });
  const initialize = createInitializationSingleflight(() => {
    calls += 1;
    if (calls === 1) return Promise.reject(firstFailure);
    return retry;
  });

  const firstAttempt = initialize();
  assert.strictEqual(initialize(), firstAttempt);
  await assert.rejects(firstAttempt, /first initialization failed/u);

  const retryAttempt = initialize();
  assert.strictEqual(initialize(), retryAttempt);
  assert.equal(calls, 2);
  assert.notStrictEqual(retryAttempt, firstAttempt);

  resolveRetry();
  await retryAttempt;
  assert.strictEqual(initialize(), retryAttempt);
  assert.equal(calls, 2);
});
