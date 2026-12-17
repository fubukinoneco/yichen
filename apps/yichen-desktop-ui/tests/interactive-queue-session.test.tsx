import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act } from "react";
import { InteractiveSession } from "../src/modules/conversation/interactive-session.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { checkedInteractiveEventPage, type InteractiveConversationRuntime, type InteractiveSession as Session,
  type InteractiveTurnCommand } from "../src/platform/interactive-conversation-runtime.js";
import { createInteractiveQueueRuntime, type InteractiveQueue, type QueueMutation } from "../src/platform/interactive-queue-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const scope = { project_id: id(1), conversation_id: id(2) };
const active = { turn_id: id(3), turn_epoch: id(4) };
const next = { turn_id: id(5), turn_epoch: id(4) };
const model = "fixture:queue";
const hash = "a".repeat(64);
const original = `  ${"Original line\n".repeat(40)}last line  `;
const entry = { entry_id: id(11), turn_id: id(12), turn_epoch: id(4), model_option_ref: null, attachment_ids: [], text: original.slice(0, 256) };
const attached = { ...entry, entry_id: id(13), turn_id: id(14), text: "With attachment", attachment_ids: [id(15)] };
type StartRequest = Extract<QueueMutation, { action: "start" }>["request"];

function required<T>(value: T): NonNullable<T> {
  assert.ok(value != null);
  return value;
}

async function fixture(context: TestContext) {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://fixture.invalid/", pretendToBeVisual: true });
  const document = dom.window.document as Document;
  const globals = { window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = new Map(Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]));
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  Object.defineProperties(dom.window, { setTimeout: { value: globalThis.setTimeout }, clearTimeout: { value: globalThis.clearTimeout } });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(document.getElementById("root")));
  const session: Session = { project_id: scope.project_id, logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: scope.conversation_id },
    target: { kind: "workbench" }, title: "Queue fixture", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const events: Array<{ version: number; sequence: number; event_id: string; kind: string; payload: object }> = [];
  const state = createInteractiveSessionState();
  let current: InteractiveQueue = { revision: 3, paused: true, entries: [entry, attached] };
  let receipt: unknown = null;
  let handleStart = (_req: StartRequest): unknown => assert.fail("Unexpected queue start");
  const receiptReads: string[] = [];
  let listReads = 0;
  const queueWrites: StartRequest[] = [];
  const turnWrites: InteractiveTurnCommand[] = [];
  const unexpected = () => assert.fail("Unexpected conversation operation");
  const runtime: InteractiveConversationRuntime = {
    async readEvents(ref, cursor, limit = 50) {
      assert.deepEqual(ref, scope);
      const segment = events.slice(cursor, cursor + limit);
      return checkedInteractiveEventPage({ events: segment, queue: current,
        next_sequence: cursor + segment.length, has_more: false, tail_incomplete: false }, cursor, limit);
    },
    modelOptions: async () => ({ default_model_option_ref: model, settings_revision: 1, catalog_revision: 1,
      options: [{ model_option_ref: model, display_name: "Fixture", operations: ["chat"], capabilities: [], enabled: true, health: "healthy", selectable: true }] }),
    async turn(action) {
      turnWrites.push(action);
      assert.equal(action.action, "steer");
      return { ...next, action: "steer", disposition: "queued", request_id: action.request.request_id, request_sha256: hash, text: action.request.text };
    },
    queue: createInteractiveQueueRuntime(async (native, operation, request) => {
      if (operation === "llm.interactive.queue.list") { listReads += 1; return current; }
      if (operation === "llm.interactive.queue.receipt") {
        assert.equal(native, "llm_interactive_queue_receipt");
        const { request_id } = request as { request_id: string };
        assert.deepEqual(request, { ...scope, request_id });
        receiptReads.push(request_id);
        return { receipt };
      }
      assert.equal(operation, "llm.interactive.queue.start");
      assert.equal(native, "llm_interactive_queue_start");
      queueWrites.push(request as StartRequest);
      return handleStart(request as StartRequest);
    }),
    listProjects: unexpected, listSessions: unexpected, selectProjectDirectory: unexpected, mutateProject: unexpected,
    mutateSession: unexpected, resolveApproval: unexpected, readAgents: unexpected,
  };
  const append = (kind: string, payload: object) => {
    const sequence = events.length + 1;
    events.push({ version: 1, sequence, event_id: id(100 + sequence), kind, payload });
  };
  return {
    state, queueWrites, turnWrites, receiptReads, append,
    listReads: () => listReads,
    onStart: (fn: typeof handleStart) => { handleStart = fn; },
    setReceipt: (value: unknown) => { receipt = value; },
    setQueue: (value: InteractiveQueue) => { current = value; },
    show: () => act(async () => root.render(<InteractiveSession active runtime={runtime} state={state} session={session} />)),
    tick: () => act(async () => context.mock.timers.tick(350)),
    text: () => document.body.textContent ?? "",
    rowSend: (index = 0) => required(document.querySelectorAll<HTMLButtonElement>('button[aria-label="发送此项"]')[index]),
    button: (label: string) => required([...document.querySelectorAll<HTMLButtonElement>("button")]
      .find((node) => (node.getAttribute("aria-label") ?? node.textContent?.trim()) === label)),
    click: (button: HTMLButtonElement) => act(async () => button.click()),
    submit: () => act(async () => required(document.querySelector("textarea")?.form).requestSubmit()),
    async dispose() {
      await act(async () => root.unmount());
      dom.window.close();
      for (const [key, descriptor] of previous) {
        if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
        else Object.defineProperty(globalThis, key, descriptor);
      }
    },
  };
}

test("real session queue button preserves protected rows and verifies only the original active promotion receipt", async (context) => {
  const f = await fixture(context);
  try {
    f.append("turn.state", { ...active, state: "waiting_model" });
    await f.show();
    assert.equal(f.rowSend().disabled, false);
    assert.match(f.rowSend().title, /插话到本轮/u);
    assert.equal(f.rowSend(1).disabled, true);
    assert.match(f.rowSend(1).title, /带附件/u);
    assert.equal(f.button("继续队列").disabled, true);
    await f.click(f.rowSend(1));
    assert.equal(f.queueWrites.length, 0);

    for (const [code, message] of [["queue_steer_incompatible", /模型或运行方式与本轮不兼容/u], ["turn_stale", /目标轮次已结束或已切换/u]] as const) {
      f.onStart(() => { throw new DesktopRuntimeError(`llm.interactive.${code}`, ""); });
      await f.click(f.rowSend());
      assert.match(f.text(), message);
      assert.match(f.text(), /本次操作未改动队列/u);
      assert.equal(f.state.read().queueMutation, null);
      assert.equal(f.state.read().queueReceiptRevision, 0);
    }

    f.onStart((req) => ({ ...active, action: "queue.start", disposition: "queued", entry_id: entry.entry_id, revision: 4,
      request_id: req.request_id, request_sha256: hash, turn_epoch: id(99) }));
    await f.click(f.rowSend());
    const submitted = required(f.queueWrites.at(-1));
    assert.deepEqual(submitted, { ...scope, request_id: submitted.request_id, expected_revision: 3, entry_id: entry.entry_id,
      expected_turn_id: active.turn_id, expected_turn_epoch: active.turn_epoch }, "never sends the clipped body or material settings");
    assert.equal(f.state.read().queueMutation?.state, "unknown");
    assert.equal(f.rowSend().disabled, true);
    await f.click(f.rowSend());
    assert.equal(f.queueWrites.length, 3);
    assert.doesNotMatch(f.text(), /已接纳插话|插话已记入/u);

    const settled = { ...active, action: "queue.start", disposition: "queued", entry_id: entry.entry_id, revision: 4,
      request_id: submitted.request_id, request_sha256: hash };
    f.setReceipt({ ...settled, entry_id: attached.entry_id });
    await f.click(f.button("核对原队列操作"));
    assert.equal(f.state.read().queueMutation?.state, "unknown");
    f.setReceipt(null);
    await f.click(f.button("核对原队列操作"));
    assert.match(f.text(), /未重新提交/u);
    assert.doesNotMatch(f.text(), /解除等待/u);
    assert.equal(f.state.read().queueMutation?.state, "unknown");

    f.setReceipt({ ...settled, promotion: { status: "pending", text: original } });
    const remainder = { revision: 4, paused: true, entries: [attached] };
    f.setQueue(remainder);
    f.append("queue.state", { ...remainder, promotion: { ...active, request_id: submitted.request_id, entry_id: entry.entry_id, status: "pending", text: original } });
    await f.click(f.button("核对原队列操作"));
    assert.deepEqual(f.receiptReads, [submitted.request_id, submitted.request_id, submitted.request_id]);
    assert.equal(f.listReads(), 0, "missing original reply cannot be settled from absence in a newer list");
    assert.match(f.text(), /插话已接纳，等待纳入/u);
    assert.doesNotMatch(f.text(), /插话已记入/u);
    assert.equal(f.state.read().queueMutation, null);
    assert.equal(f.state.read().queueReceiptRevision, 4);

    f.append("item.completed", { ...active, item_id: submitted.request_id, item_type: "user_message", text: original, part_index: 0, complete: true });
    f.append("turn.state", { ...active, state: "completed" });
    await f.tick();
    assert.match(f.text(), /插话已记入本轮记录/u);
    assert.doesNotMatch(f.text(), /模型已收到/u);
    assert.equal(f.rowSend().disabled, false, "an attachment can still be sent as a new idle turn");
    f.onStart((req) => ({ turn_id: attached.turn_id, turn_epoch: attached.turn_epoch, action: "queue.start", disposition: "accepted",
      revision: 5, request_id: req.request_id, request_sha256: hash }));
    await f.click(f.rowSend());
    const idle = required(f.queueWrites.at(-1));
    assert.deepEqual(idle, { ...scope, request_id: idle.request_id, expected_revision: 4, entry_id: attached.entry_id });
    assert.equal(f.queueWrites.length, 4);
    assert.equal(f.turnWrites.length, 0);
  } finally { await f.dispose(); }
});

test("queue and composer respect the actual turn model across direct and queued CLI activations", async (context) => {
  const f = await fixture(context);
  try {
    const cli = { ...entry, ...next, entry_id: id(31), model_option_ref: "official-cli:codex" };
    const other = { ...entry, entry_id: id(32), turn_id: id(33), model_option_ref: "fixture:other" };
    const same = { ...entry, model_option_ref: model };
    f.state.update((current) => ({ ...current, text: "Keep this draft", revision: 1 }));
    f.setQueue({ revision: 3, paused: false, entries: [cli, other, same] });
    f.append("turn.command", { ...active, action: "start", disposition: "accepted", request_id: id(6), request_sha256: hash,
      text: "First", model_option_ref: model, attachment_ids: [] });
    f.append("turn.state", { ...active, state: "waiting_model" });
    await f.show();
    assert.match(f.rowSend().title, /官方 CLI/u);
    assert.match(f.rowSend(1).title, /模型不同/u);
    assert.equal(f.rowSend(2).disabled, false);
    await f.click(f.rowSend());
    await f.click(f.rowSend(1));

    f.append("turn.state", { ...active, state: "completed" });
    const rest = { revision: 4, paused: false, entries: [other, same] };
    f.append("queue.state", { ...rest, activated: next });
    f.setQueue(rest);
    f.append("turn.state", { ...next, state: "waiting_model" });
    await f.tick();
    assert.equal(f.rowSend().disabled, true);
    assert.match(f.rowSend().title, /官方 CLI/u);
    await f.click(f.button("选择发送方式"));
    assert.equal(f.button("插话").disabled, true);
    assert.equal(f.button("插话").title, f.rowSend().title);
    assert.equal(f.button("排队发送").disabled, false);
    await f.click(f.rowSend());
    assert.equal(f.queueWrites.length, 0);
    assert.equal(f.turnWrites.length, 0);

    f.append("turn.state", { ...next, state: "interrupted" });
    const paused = { ...rest, revision: 5, paused: true };
    f.append("queue.state", paused);
    f.setQueue(paused);
    await f.tick();
    assert.equal(f.rowSend().disabled, false);
    assert.equal(f.rowSend().title, "立即发送");
    assert.equal(f.state.read().text, "Keep this draft");
    const direct = { ...active, turn_id: id(34) };
    f.append("turn.command", { ...direct, action: "start", disposition: "accepted", request_id: id(35), request_sha256: hash,
      text: "Direct", model_option_ref: "official-cli:antigravity", attachment_ids: [] });
    f.append("turn.state", { ...direct, state: "waiting_model" });
    window.dispatchEvent(new window.Event("focus"));
    await f.tick();
    assert.equal(f.rowSend(1).disabled, true);
    assert.match(f.rowSend(1).title, /官方 CLI/u);
  } finally { await f.dispose(); }
});

test("manual compaction keeps the queue in place and names the reason without attempting a mutation", async (context) => {
  const f = await fixture(context);
  try {
    f.append("turn.command", { ...active, action: "context.compact", disposition: "accepted", request_id: id(6), request_sha256: hash, model_option_ref: model });
    f.append("turn.state", { ...active, state: "waiting_model" });
    await f.show();
    assert.equal(f.rowSend().disabled, true);
    assert.match(f.rowSend().title, /上下文压缩尚未结束/u);
    await f.click(f.rowSend());
    assert.equal(f.queueWrites.length, 0);
    assert.match(f.text(), /待发送 2/u);
  } finally { await f.dispose(); }
});

test("a chosen draft steer cannot become an unattended new turn or be retargeted to the next active turn", async (context) => {
  const f = await fixture(context);
  try {
    f.state.update((current) => ({ ...current, text: "Keep this draft", revision: 1 }));
    f.append("turn.state", { ...active, state: "waiting_model" });
    await f.show();
    await f.click(f.button("选择发送方式"));
    await f.click(f.button("插话"));
    assert.equal(f.button("插话到本轮").disabled, false);

    f.append("turn.state", { ...active, state: "interrupted" });
    await f.tick();
    assert.equal(f.button("插话到本轮").disabled, true);
    assert.match(f.text(), /原轮次已结束或已切换，草稿未发送/u);
    await f.click(f.button("选择发送方式"));
    assert.equal(f.button("新一轮").disabled, false, "starting a new turn is a separate deliberate selection");
    await f.submit();
    assert.equal(f.state.read().text, "Keep this draft");
    assert.equal(f.turnWrites.length, 0);

    f.append("turn.state", { ...next, state: "waiting_model" });
    window.dispatchEvent(new window.Event("focus"));
    await f.tick();
    assert.equal(f.button("插话到本轮").disabled, true);
    await f.submit();
    assert.equal(f.turnWrites.length, 0);
    await f.click(f.button("插话"));
    assert.equal(f.button("插话到本轮").disabled, false, "only reselecting the mode binds the new active turn");
    await f.click(f.button("插话到本轮"));
    const write = required(f.turnWrites[0]);
    assert.deepEqual(write, { action: "steer", request: { ...scope, request_id: write.request.request_id, text: "Keep this draft",
      expected_turn_id: next.turn_id, expected_turn_epoch: next.turn_epoch } });
    assert.equal(f.turnWrites.length, 1);
    assert.equal(f.queueWrites.length, 0);
  } finally { await f.dispose(); }
});
