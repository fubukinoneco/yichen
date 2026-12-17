import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { conversationMarkdownCitationRefs } from "../src/ai/conversation-markdown.js";
import { ConversationTargets } from "../src/ai/conversation-targets.js";
import { useInteractiveCitations } from "../src/modules/conversation/interactive-citations.js";
import { InteractiveMessageActions } from "../src/modules/conversation/interactive-message-actions.js";
import { InteractiveMessages } from "../src/modules/conversation/interactive-messages.js";
import { interactiveCompletedRounds } from "../src/modules/conversation/interactive-rounds.js";
import { InteractiveSession } from "../src/modules/conversation/interactive-session.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "../src/modules/conversation/interactive-transcript.js";
import { createInteractiveCitationRuntime, interactiveCitationTextDigest, type InteractiveCitationAnchor,
  type InteractiveCitationRuntime } from "../src/platform/interactive-citation-runtime.js";
import { createInteractiveConversationRuntime, type InteractiveConversationRef, type InteractiveEvent,
  type InteractiveHistoryPage, type InteractiveSession as Session, type InteractiveTurn } from "../src/platform/interactive-conversation-runtime.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const scope = { project_id: id(1), conversation_id: id(2) };
const ref = (digit: string) => "web-source:" + digit.repeat(64);
const first = ref("a"), second = ref("b"), missing = ref("c"), codeRef = ref("d");
const mark = (source: string) => `[[cite:${source}]]`;
const url = "https://example.test/article/first", secondUrl = "https://example.test/article/second";
const citationButton = ".conversation-markdown__citation";
const term = (value: number): InteractiveTurn => ({ turn_id: id(value), turn_epoch: id(value + 1), state: "completed", code: null,
  final_item_id: id(value + 2) });
const digest = (text: string) => createHash("sha256").update(text, "utf8").digest("hex");
const anchor = (turn: InteractiveTurn, text: string, terminal = id(43)): InteractiveCitationAnchor => ({
  turn_id: turn.turn_id, turn_epoch: turn.turn_epoch, item_id: turn.final_item_id!, terminal_event_id: terminal, text_sha256: digest(text),
});
type Row = Extract<InteractiveTranscriptRow, { kind: "message" }>;
function row(turn: InteractiveTurn, text: string, override: Partial<Row["message"]> = {}): Row {
  const message = { turn_id: turn.turn_id, turn_epoch: turn.turn_epoch, item_id: turn.final_item_id!, message_id: turn.final_item_id!,
    role: "assistant" as const, channel: "final_answer" as const, text, complete: true, nextPart: 1, attachmentIds: [], ...override };
  return { kind: "message", key: interactiveTurnKey(message) + "/" + message.message_id, message };
}

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

function mount(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const writes: string[] = [];
  Object.defineProperty(dom.window.navigator, "clipboard", { value: { async writeText(text: string) { writes.push(text); } } });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, navigator: dom.window.navigator, IS_REACT_ACT_ENVIRONMENT: true,
    crypto: { subtle: { async digest(algorithm: string, bytes: Uint8Array) {
      assert.equal(algorithm, "SHA-256");
      return Uint8Array.from(createHash("sha256").update(bytes).digest()).buffer;
    } } } };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, value });
  const container = doc.querySelector("div")!;
  const root = createRoot(container);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  });
  return { container, writes, render: (view: ReactNode) => act(async () => root.render(view)),
    click: (selector: string, index = 0) => act(async () => {
      const button = container.querySelectorAll<HTMLButtonElement>(selector)[index];
      assert.ok(button, selector);
      button.click();
    }) };
}

test("the private citation IPC is opt-in and validates exact, bounded data", async () => {
  const text = "\u6b63\u6587\r\n" + mark(first) + " ";
  assert.equal(await interactiveCitationTextDigest(text), digest(text));
  const anchors = [anchor(term(40), text), anchor(term(50), text)];
  const calls: unknown[] = [];
  const expected = { anchor: 0, source_ref: first, url };
  let response: unknown = { citations: [expected] };
  const runtime = createInteractiveConversationRuntime(async (name, op, request) => {
    calls.push([name, op, request]);
    return response;
  }, { nativeCitations: true }).citations!;
  assert.equal(createInteractiveConversationRuntime(async () => assert.fail("not configured")).citations, undefined);
  assert.deepEqual(await runtime.list(scope, []), []);
  assert.deepEqual(await runtime.list(scope, anchors), [expected]);
  assert.deepEqual(calls, [["conversation_framework_citations_list", "conversation.framework.citations.list", { ...scope, anchors }]]);
  await assert.rejects(runtime.list(scope, [{ ...anchors[0]!, terminal_event_id: "invalid" }]), /citation_request_invalid/u);
  assert.equal(calls.length, 1);
  for (const citations of [
    [{ ...expected, anchor: anchors.length }], [{ ...expected, source_ref: first.toUpperCase() }],
    [{ ...expected, title: "unapproved field" }], [expected, expected],
    ["http://example.test/path", "https://u@example.test/path", "https://example.test/path?", "https://example.test/path#",
      "https://example.test/old/../changed", "https://ipc.localhost/location", "https://example.test:8443/path", "https://example.test/" + "a".repeat(2048)],
  ]) {
    response = { citations: citations.every((entry) => typeof entry === "string") ?
      citations.map((entry) => ({ ...expected, url: entry })) : citations };
    await assert.rejects(runtime.list(scope, anchors), /citation_list_invalid/u);
  }
  response = { citations: Array.from({ length: 17 }, (_, index) => ({ ...expected, source_ref: "web-source:" + index.toString(16).padStart(64, "0") })) };
  await assert.rejects(runtime.list(scope, anchors), /citation_list_invalid/u);
});

test("the renderer confirms only prose markers on a complete final item and keeps copy and links unchanged", async (t) => {
  const { container, click, render, writes } = mount(t);
  const final = { ...term(40), final_item_ids: [id(39), id(42)] };
  const codeOnly = term(50), plain = term(60), streaming = term(70), cropped = term(80), withoutTerminal = term(90);
  const fence = "```";
  const ordinaryLink = "https://example.test/ordinary";
  const prose = "**\u6b63\u6587" + mark(second) + "**" + mark(first) + " " + mark(second) + " " + mark(missing);
  const code = mark(first) + "\n" + mark(codeRef);
  const text = [prose, "`" + mark(codeRef) + "`", fence + "text\n" + code + "\n" + fence,
    "\\" + mark(codeRef), "[ordinary " + mark(codeRef) + " and " + mark(codeRef) + "](" + ordinaryLink + ")",
    "https://example.test/link" + mark(codeRef)].join("\n\n");
  assert.deepEqual(conversationMarkdownCitationRefs(text), [second, first, missing]);
  const earlierFinal = row(final, "Earlier final " + mark(first), { message_id: id(39), item_id: id(39) });
  const commentary = row(final, "Progress " + mark(first), { channel: "commentary", message_id: id(38), item_id: id(38) });
  const human = row(final, "User " + mark(first), { role: "user", message_id: id(37), item_id: id(37) });
  const rows = [human, commentary, earlierFinal, row(final, text), row(codeOnly, "`" + mark(codeRef) + "`"), row(plain, "Plain " + ordinaryLink),
    row(streaming, mark(first), { complete: false }), row(cropped, mark(first), { missingStart: true }), row(withoutTerminal, mark(first))];
  const turns = new Map([final, codeOnly, plain, streaming, cropped, withoutTerminal].map((turn) => [interactiveTurnKey(turn), turn]));
  const terminals = new WeakMap([final, codeOnly, plain, streaming, cropped].map((turn) => [turn, id(43)]));
  const calls: unknown[] = [], opens: string[] = [];
  const runtime = createInteractiveCitationRuntime(async (_name, _operation, request) => {
    calls.push(request);
    return { citations: [{ anchor: 0, source_ref: first, url }, { anchor: 0, source_ref: second, url: secondUrl },
      { anchor: 0, source_ref: codeRef, url: "https://example.test/code" }] };
  });
  const openLink = async (address: string) => { opens.push(address); };
  function View({ opener }: { opener?: typeof openLink }) {
    const citationsForMessage = useInteractiveCitations(runtime, scope, rows, turns, terminals, "confirmed", opener);
    return <ConversationTargets.Provider value={opener === undefined ? null : { openLink: opener }}>
      <InteractiveMessages rows={rows} turns={turns} rounds={interactiveCompletedRounds(rows, turns)} citationsForMessage={citationsForMessage}
        finalActions={(_row, raw) => <InteractiveMessageActions text={raw} />} />
    </ConversationTargets.Provider>;
  }
  await render(<View />);
  assert.deepEqual(calls, []);
  await render(<View opener={openLink} />);
  const request = { ...scope, anchors: [anchor(final, text)] };
  assert.deepEqual(calls, [request]);
  assert.deepEqual([...container.querySelectorAll(citationButton)].map((button) => button.textContent), ["1", "2", "1"]);
  assert.equal(container.querySelectorAll("strong > " + citationButton).length, 1);
  assert.ok(container.textContent?.includes(mark(missing)));
  assert.equal(container.querySelector("pre > code")?.textContent, code);
  assert.equal(container.querySelector("p > code")?.textContent, mark(codeRef));
  assert.ok(container.textContent?.includes("User " + mark(first)));
  assert.ok(container.textContent?.includes("Progress " + mark(first)));
  assert.equal(container.querySelector(`${citationButton}[href], a, iframe`), null);
  assert.deepEqual(opens, []);
  await click(`button[title="${ordinaryLink}"]`);
  assert.deepEqual(calls, [request]);
  assert.deepEqual(opens, [ordinaryLink]);
  await click(citationButton, 1);
  assert.deepEqual(calls, [request, request]);
  assert.deepEqual(opens, [ordinaryLink, url]);
  await click('[aria-label="复制代码"]');
  await click(`[data-interactive-record="${row(final, text).key}"] button[aria-label="复制消息"]`);
  assert.deepEqual(writes, [code, earlierFinal.message.text + "\n\n" + text]);
});

test("a delayed read cannot open a source after navigation and a changed or revoked source becomes literal text", async (t) => {
  const { container, click, render } = mount(t);
  const final = term(40), text = "Article " + mark(first), rows = [row(final, text)];
  const turns = new Map([[interactiveTurnKey(final), final]]), terminals = new WeakMap([[final, id(43)]]);
  const oldScope = scope, otherScope = { ...scope, conversation_id: id(3) };
  const item = { anchor: 0, source_ref: first, url };
  const heldClick = deferred<unknown>();
  let answer: unknown | Promise<unknown> = { citations: [item] };
  const calls: unknown[] = [], opens: string[] = [];
  let denied = false;
  const runtime = createInteractiveCitationRuntime(async (_name, _operation, request) => {
    calls.push(request);
    if (denied) throw new Error("fixture denied");
    return answer;
  });
  const openLink = async (address: string) => { opens.push(address); };
  function View({ currentScope, revision }: { currentScope: InteractiveConversationRef; revision: string }) {
    const citationsForMessage = useInteractiveCitations(runtime, currentScope, rows, turns, terminals, revision, openLink);
    return <InteractiveMessages rows={rows} turns={turns} citationsForMessage={citationsForMessage} />;
  }
  await render(<View currentScope={oldScope} revision="1" />);
  assert.equal(container.querySelectorAll(citationButton).length, 1);
  answer = heldClick.promise;
  await click(citationButton);
  assert.ok(container.querySelector<HTMLButtonElement>(citationButton)?.disabled);
  assert.deepEqual(opens, []);
  answer = { citations: [] };
  await render(<View currentScope={otherScope} revision="1" />);
  assert.equal(container.querySelector(citationButton), null);
  assert.equal(container.querySelector(".conversation-markdown")?.textContent, text);
  await act(async () => heldClick.resolve({ citations: [item] }));
  assert.deepEqual(opens, []);
  answer = { citations: [item] };
  await render(<View currentScope={oldScope} revision="2" />);
  answer = { citations: [{ ...item, url: secondUrl }] };
  await click(citationButton);
  assert.equal(container.querySelector(citationButton), null);
  assert.equal(container.querySelector(".conversation-markdown")?.textContent, text);
  assert.deepEqual(opens, []);
  answer = { citations: [item] };
  await render(<View currentScope={oldScope} revision="3" />);
  denied = true;
  await click(citationButton);
  assert.equal(container.querySelector(citationButton), null);
  assert.deepEqual(opens, []);
  assert.deepEqual(calls, [oldScope, oldScope, otherScope, oldScope, oldScope, oldScope, oldScope].map((candidate) =>
    ({ ...candidate, anchors: [anchor(final, text)] })));
});

test("the workbench host binds cold history and standalone chats to the original terminal event within their own scope", { timeout: 5_000 }, async (t) => {
  const { container, render } = mount(t);
  const final = term(40), text = mark(first) + "\n\u5b8c\u6210";
  const session: Session = { ...scope, logical_project: false, owner_epoch: 3, permission_mode: "user_approval",
    state: "open", revision: 1, title: "Citation fixture", created_at_unix_ms: 1, updated_at_unix_ms: 1,
    session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: scope.conversation_id }, target: { kind: "workbench" },
    capabilities: { send: true, rename: true, close: true } };
  const soloScope = { project_id: id(8), conversation_id: id(9) };
  const standalone: Session = { ...session, project_id: soloScope.project_id, logical_project: true,
    session: { ...session.session, conversation_id: soloScope.conversation_id } };
  const events: InteractiveEvent[] = [
    { kind: "item.completed", sequence: 1, eventId: id(60), payload: { turn_id: final.turn_id, turn_epoch: final.turn_epoch,
      item_id: final.final_item_id!, item_type: "assistant_message", channel: "final_answer", text } },
    { kind: "turn.state", sequence: 2, eventId: id(61), payload: final },
  ];
  const page: InteractiveHistoryPage = { startSequence: 0, page: { events, nextSequence: 2, live: { items: [], revision: 0 }, hasMore: false,
    tailIncomplete: false, retryAfterMs: null }, state: { activeTurns: [], approvals: [], terminal: final, compacting: false, receipts: new Map() } };
  const started = deferred<void>();
  const soloStarted = deferred<void>();
  const confirm = deferred<InteractiveHistoryPage>();
  const catalogReady = deferred<void>();
  const calls: unknown[] = [];
  const citations: InteractiveCitationRuntime = createInteractiveCitationRuntime(async (_name, _operation, request) => {
    calls.push(request);
    return { citations: [{ anchor: 0, source_ref: first, url }] };
  });
  const runtime = { ...createInteractiveConversationRuntime(async () => assert.fail("unexpected desktop invocation")), citations,
    async modelOptions() {
      await catalogReady.promise;
      return { default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 };
    },
    async readHistory(target: InteractiveConversationRef, _epoch: number, request: { mode: string }) {
      if (request.mode === "preview") return page;
      assert.equal(request.mode, "current");
      if (target.conversation_id === scope.conversation_id) started.resolve(undefined);
      else {
        assert.deepEqual(target, soloScope);
        soloStarted.resolve(undefined);
      }
      return confirm.promise;
    },
  };
  const state = createInteractiveSessionState();
  const openLink = async () => assert.fail("read-only test");
  const soloState = createInteractiveSessionState();
  const view = (selected: Session, canOpen = true) => <ConversationTargets.Provider value={canOpen ? { openLink } : null}>
    <InteractiveSession active key={selected.session.conversation_id} session={selected} runtime={runtime} state={selected.logical_project ? soloState : state} />
  </ConversationTargets.Provider>;
  await render(view(session));
  assert.deepEqual(calls, []);
  await act(async () => { await started.promise; confirm.resolve(page); });
  assert.ok(container.textContent?.includes("\u5b8c\u6210"));
  assert.deepEqual(calls, []);
  assert.equal(container.querySelector(citationButton), null);
  await act(async () => { catalogReady.resolve(undefined); });
  assert.deepEqual(calls, [{ ...scope, anchors: [anchor(final, text, id(61))] }]);
  assert.equal(container.querySelectorAll(citationButton).length, 1);
  await render(view(standalone));
  await act(async () => { await soloStarted.promise; });
  assert.equal(container.querySelectorAll(citationButton).length, 1);
  assert.deepEqual(calls, [scope, soloScope].map((target) => ({ ...target, anchors: [anchor(final, text, id(61))] })));
  await render(view(standalone, false));
  assert.equal(container.querySelector(citationButton), null);
  assert.equal(calls.length, 2);
});
