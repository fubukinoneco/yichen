import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act, useState } from "react";
import type { InteractiveInspectorProjection } from "../src/modules/conversation/interactive-inspector-projection.js";
import { InteractiveSession } from "../src/modules/conversation/interactive-session.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { InteractiveUsageSummary } from "../src/modules/conversation/interactive-usage-summary.js";
import {
  checkedInteractiveEventPage, type InteractiveConversationRuntime, type InteractiveSession as Session, type InteractiveTurnCommand,
  type InteractiveTurnReceipt, type InteractiveTurnRef,
} from "../src/platform/interactive-conversation-runtime.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const modelRef = "fixture:compaction";
const makeSession = (value: number, title: string): Session => ({
  project_id: id(1), logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
  session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: id(value) },
  target: { kind: "workbench" }, title, state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true },
});
const primary = makeSession(2, "Compaction");
const sibling = makeSession(3, "Ordinary");
const turn = { turn_id: id(4), turn_epoch: id(5) };
const failureCode = "llm.interactive.compaction_response_invalid";
type CompactionReceipt = Extract<InteractiveTurnReceipt, { action: "context.compact" }>;
type Terminal = "completed" | "failed" | "interrupted";

function required<T>(value: T | null | undefined): T {
  assert.ok(value != null);
  return value;
}
function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((done) => { resolve = done; });
  return { promise, resolve };
}
const frame = (sequence: number, kind: string, payload: object) =>
  ({ version: 1, sequence, event_id: id(sequence), kind, payload });

async function fixture(context: TestContext, delayAdmission = false) {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://fixture.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  let hidden = false;
  Object.defineProperties(doc, {
    visibilityState: { get: () => hidden ? "hidden" : "visible" },
    hidden: { get: () => hidden },
  });
  Object.defineProperties(dom.window, {
    setTimeout: { value: globalThis.setTimeout },
    clearTimeout: { value: globalThis.clearTimeout },
  });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(doc.getElementById("root")));
  const history = new Map<string, ReturnType<typeof frame>[]>();
  const states = new Map([primary, sibling].map((session) => {
    const key = session.session.conversation_id;
    const state = createInteractiveSessionState();
    state.update((current) => ({ ...current, text: session.title + " draft", revision: 1, choice: { kind: "workbench", modelRef } }));
    history.set(key, []);
    return [key, state] as const;
  }));
  const state = (session: Session) => required(states.get(session.session.conversation_id));
  const reads: Array<{ conversation: string; cursor: number; next: number; wait: number }> = [];
  const writes: InteractiveTurnCommand[] = [];
  const receiptReads: string[] = [];
  const admission = delayAdmission ? deferred() : null;
  let nextRead: ReturnType<typeof deferred> | null = null;
  let latestReceipt: CompactionReceipt | null = null;
  const unexpected = () => assert.fail("unexpected conversation operation");
  const runtime: InteractiveConversationRuntime = {
    modelOptions: async () => ({
      default_model_option_ref: modelRef, catalog_revision: 1, settings_revision: 1,
      options: [{ model_option_ref: modelRef, display_name: "Fixture", operations: ["chat"], capabilities: [],
        enabled: true, health: "healthy", selectable: true }],
    }),
    async readEvents(scope, cursor, limit = 50, wait = 0) {
      assert.equal(scope.project_id, primary.project_id);
      const events = required(history.get(scope.conversation_id)).slice(cursor, cursor + limit);
      const next = cursor + events.length;
      reads.push({ conversation: scope.conversation_id, cursor, next, wait });
      const held = nextRead;
      nextRead = null;
      if (held !== null) await held.promise;
      return checkedInteractiveEventPage({ events, next_sequence: next, has_more: false, tail_incomplete: false }, cursor, limit);
    },
    async turn(command) {
      writes.push(command);
      assert.ok(command.action === "context.compact");
      assert.equal(command.request.conversation_id, primary.session.conversation_id);
      const receipt: CompactionReceipt = { ...turn, action: command.action, disposition: "accepted", request_id: command.request.request_id,
        request_sha256: "a".repeat(64), model_option_ref: command.request.model_option_ref ?? modelRef };
      latestReceipt = receipt;
      if (admission !== null) await admission.promise;
      return receipt;
    },
    async readCompactionReceipt(_scope, requestId) { receiptReads.push(requestId); return null; },
    listProjects: unexpected, listSessions: unexpected, selectProjectDirectory: unexpected, mutateProject: unexpected,
    mutateSession: unexpected, resolveApproval: unexpected, readAgents: unexpected,
  };
  function View({ session }: { session: Session }) {
    const [projection, setProjection] = useState<InteractiveInspectorProjection | null>(null);
    return <><InteractiveSession key={session.session.conversation_id} active session={session}
      state={state(session)} runtime={runtime} onInspectorProjection={setProjection} />
      <InteractiveUsageSummary projection={projection} /></>;
  }
  function append(kind: string, payload: object) {
    const source = required(history.get(primary.session.conversation_id));
    source.push(frame(source.length + 1, kind, payload));
  }
  function start(receipt: CompactionReceipt) {
    append("turn.command", receipt);
    append("compaction.state", { ...turn, state: "started", before_tokens: 39227 });
    append("turn.state", { ...turn, state: "waiting_model", code: "llm.interactive.compacting" });
  }
  function finish(status: Terminal) {
    append("compaction.state", status === "completed" ? { ...turn, state: status, before_tokens: 39227, after_tokens: 25408, checkpoint_id: id(6) }
      : { ...turn, state: "failed", before_tokens: 39227, code: status === "interrupted" ? "llm.interactive.compaction_cancelled" : failureCode });
    append("turn.state", { ...turn, state: status, code: status === "failed" ? "llm.interactive.compaction_failed" : null, working_ms: 173339 });
  }
  const button = () => required(doc.querySelector<HTMLButtonElement>(".interactive-inspector__heading button"));
  return {
    doc, state, reads, writes, receiptReads, append, start, finish,
    select: (session = primary) => act(async () => root.render(<View session={session} />)),
    tick: (ms: number) => act(async () => context.mock.timers.tick(ms)),
    visibility: (value: boolean) => act(async () => {
      hidden = value;
      doc.dispatchEvent(new dom.window.Event("visibilitychange"));
    }),
    async compact(record: (receipt: CompactionReceipt) => void = () => {}) {
      await act(async () => {
        assert.equal(button().disabled, false);
        button().click();
        record(required(latestReceipt));
      });
      return required(latestReceipt);
    },
    deferRead() {
      const held = deferred();
      nextRead = held;
      return () => act(async () => held.resolve());
    },
    acknowledge: () => act(async () => required(admission).resolve()),
    displayed: () => [...doc.querySelectorAll("[data-compaction]")].map((row) => row.getAttribute("data-compaction")),
    assertLocked(value: boolean) {
      assert.equal(button().disabled, value, "manual compaction button");
      assert.equal(required(doc.querySelector<HTMLButtonElement>('button[type="submit"]')).disabled, value, "ordinary send button");
    },
    async dispose() {
      await act(async () => root.unmount());
      dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
        else Object.defineProperty(globalThis, name, descriptor);
      }
    },
  };
}

test("a foreground compaction failure is shown and does not keep either button locked", async (context) => {
  const f = await fixture(context);
  try {
    await f.select();
    await f.compact(f.start);
    assert.deepEqual(f.displayed(), ["started"]);
    f.assertLocked(true);
    f.finish("failed");
    await f.tick(300);
    assert.deepEqual(f.displayed(), ["failed"]);
    assert.ok(f.doc.querySelector('[data-compaction="failed"]')?.textContent?.includes(failureCode));
    f.assertLocked(false);
    assert.equal(f.writes.length, 1);
  } finally { await f.dispose(); }
});

test("hidden compaction does not poll, and reappearing reconciles from the last safe cursor after an old reply", async (context) => {
  const f = await fixture(context);
  try {
    await f.select();
    await f.compact(f.start);
    const old = f.deferRead();
    await f.tick(300);
    const active = { conversation: primary.session.conversation_id, cursor: 3, next: 3, wait: 1000 };
    assert.deepEqual(f.reads.at(-1), active);
    await f.visibility(true);
    const before = f.reads.length;
    f.finish("completed");
    await f.tick(15_000);
    assert.equal(f.reads.length, before);
    await f.visibility(false);
    await f.tick(1);
    assert.equal(f.reads.length, before, "no overlapping read when the old request is still pending");
    await old();
    await f.tick(1);
    assert.deepEqual(f.reads.at(-1), { ...active, next: 5, wait: 0 });
    assert.deepEqual(f.displayed(), ["completed"]);
    f.assertLocked(false);
    assert.equal(f.writes.length, 1);
  } finally { await f.dispose(); }
});

for (const status of ["completed", "failed", "interrupted"] as const) {
  test(`a durable ${status} compaction unlocks the reopened session before the old IPC reply`, async (context) => {
    const f = await fixture(context, true);
    try {
      await f.select();
      await f.compact(f.start);
      await f.tick(2_000);
      f.assertLocked(true);
      const old = f.deferRead();
      await f.tick(300);
      assert.deepEqual(f.reads.at(-1), { conversation: primary.session.conversation_id, cursor: 3, next: 3, wait: 1000 });
      f.finish(status);
      await f.select(sibling);
      await old();
      assert.deepEqual(f.displayed(), []);
      assert.equal(f.doc.querySelector("textarea")?.value, "Ordinary draft");
      f.assertLocked(false);

      await f.select();
      assert.deepEqual(f.displayed(), [status === "interrupted" ? "failed" : status]);
      f.assertLocked(false);
      const settled = f.state(primary).read();
      assert.equal(settled.compaction, null);
      const siblingState = f.state(sibling).read();
      const readsBeforeAck = f.reads.length;
      await f.acknowledge();
      assert.equal(f.state(primary).read(), settled, "the late IPC reply cannot replace the settled state");
      assert.equal(f.state(sibling).read(), siblingState);
      assert.equal(f.reads.length, readsBeforeAck, "the unmounted submitter cannot refresh either view");
      for (const elapsed of [2_000, 2_000, 2_000, 500]) await f.tick(elapsed);
      f.assertLocked(false);
      assert.equal(f.writes.length, 1, "switching and reconciling never sends again");
      assert.deepEqual(f.receiptReads, []);
    } finally { await f.dispose(); }
  });
}

type SafetyCase = Readonly<{ label: string; receipt: "matching" | "other request" | "other model" | "absent";
  state: "queued" | "waiting_model" | "completed" | "none"; reference?: InteractiveTurnRef }>;
const safetyCases: readonly SafetyCase[] = [
  { label: "the matching turn is queued", receipt: "matching", state: "queued" },
  { label: "the matching turn is active", receipt: "matching", state: "waiting_model" },
  { label: "the terminal is for another turn", receipt: "matching", state: "completed", reference: { ...turn, turn_id: id(8) } },
  { label: "the terminal is for an old epoch", receipt: "matching", state: "completed", reference: { ...turn, turn_epoch: id(9) } },
  { label: "only the compaction record is terminal", receipt: "matching", state: "none" },
  { label: "the receipt is for another request", receipt: "other request", state: "completed" },
  { label: "the receipt disagrees with the submitted model", receipt: "other model", state: "completed" },
  { label: "the original receipt is absent", receipt: "absent", state: "completed" },
];
for (const evidence of safetyCases) {
  test(`reopening keeps an unresolved compaction locked when ${evidence.label}`, async (context) => {
    const f = await fixture(context, true);
    try {
      await f.select();
      const receipt = await f.compact();
      if (evidence.receipt !== "absent") f.append("turn.command", { ...receipt,
        ...(evidence.receipt === "other request" ? { request_id: id(10) } : {}),
        ...(evidence.receipt === "other model" ? { model_option_ref: "fixture:wrong" } : {}),
      });
      const scope = evidence.reference ?? turn;
      if (evidence.state === "none") f.append("compaction.state", { ...scope,
        state: "completed", before_tokens: 39227, after_tokens: 25408, checkpoint_id: id(6) });
      else f.append("turn.state", { ...scope, state: evidence.state, code: null });
      await f.select(sibling);
      f.assertLocked(false);
      await f.select();
      f.assertLocked(true);
      assert.equal(f.state(primary).read().compaction?.state, "submitting");
      assert.equal(f.writes.length, 1);
      assert.deepEqual(f.receiptReads, []);
    } finally { await f.dispose(); }
  });
}
