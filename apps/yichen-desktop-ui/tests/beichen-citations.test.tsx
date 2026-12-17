import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, type ReactNode } from "react";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import { aiFloatingReducer, initialAiFloatingState, isWholeNativeHistoryBody, type AiConversationBlock,
  type AiConversationMessage, type AiFloatingState } from "../src/ai/ai-floating-state.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { readNativeBeichenCitations, type BeichenCitationRequest } from "../src/platform/beichen-citation-runtime.js";
import { conversationSessionKey, nativeConversationDirectory } from "../src/platform/conversation-session-runtime.js";
import { AiConversationSurface } from "../src/ui/ai-floating-layer.js";
import { ConversationWindowSurface, type ConversationWindowSurfaceProps } from "../src/ui/conversation-window-surface.js";

const workspaceId = "a".repeat(32);
const firstSession = "202612130906", secondSession = "202612130906-1";
const requestId = (number: number) => `conversation-${number.toString(16).padStart(16, "0")}`;
const digest = (text: string) => createHash("sha256").update(text, "utf8").digest("hex");
const sourceRef = (url: string) => `web-source:${digest(url)}`;
const firstUrl = "https://example.test/sources/first", secondUrl = "https://example.test/sources/second";
const first = sourceRef(firstUrl), second = sourceRef(secondUrl);
const missing = sourceRef("https://example.test/sources/unverified"), code = sourceRef("https://example.test/sources/code");
const mark = (ref: string) => `[[cite:${ref}]]`;
const noCitations = { citations: [] };
const single = { citations: [{ source_ref: first, url: firstUrl }] };
const both = { citations: [{ source_ref: second, url: secondUrl }, ...single.citations] };
const citationButton = ".conversation-markdown__citation";
const target = (conversation_id: string) => ({ authority: "native" as const, source_workspace_id: workspaceId, conversation_id });
const anchor = (session_id: string, request_id: string, text: string): BeichenCitationRequest => ({
  workspace_id: workspaceId, session_id, request_id, text_sha256: digest(text),
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((accept) => { resolve = accept; });
  return { promise, resolve };
}

const textBlock = (text: string) => ({ kind: "text" as const, text });
function historyRow(id: string, blocks: readonly AiConversationBlock[], override: Partial<AiConversationMessage> = {}): AiConversationMessage {
  const body = blocks.flatMap((block) => block.kind === "text" ? [block.text] : []).join("");
  return { id: `${id}:assistant`, requestId: id, role: "assistant", blocks, attachments: [],
    ...(isWholeNativeHistoryBody("assistant", body, blocks.length, blocks, []) ? { nativePublicBody: true } : {}), ...override };
}

function stored(sessionId: string, messages: readonly AiConversationMessage[]): AiFloatingState {
  return aiFloatingReducer(aiFloatingReducer({ ...initialAiFloatingState, historyScope: "owner" },
    { type: "ai.history_session_opened", sessionId }),
  { type: "ai.history_messages_loaded", sessionId, messages, nextCursor: null, prepend: false });
}

async function mount(t: TestContext, read: (request: BeichenCitationRequest) => unknown) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  const nativeCrypto = globalThis.crypto;
  const globals = { window: dom.window, document: doc, navigator: dom.window.navigator, HTMLElement: dom.window.HTMLElement,
    IS_REACT_ACT_ENVIRONMENT: true, isTauri: true, crypto: { getRandomValues: nativeCrypto.getRandomValues.bind(nativeCrypto),
      randomUUID: nativeCrypto.randomUUID.bind(nativeCrypto),
      subtle: { async digest(name: string, bytes: Uint8Array) {
        assert.equal(name, "SHA-256");
        return Uint8Array.from(createHash("sha256").update(bytes).digest()).buffer;
      } } } };
  const previous = Object.keys(globals).map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { configurable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  t.mock.method(nativeConversationDirectory, "list", async ({ state }: { state: "open" | "closed" }) => ({
    sessions: [firstSession, secondSession].map((sessionId) => ({ session: target(sessionId), target: { kind: "beichen" as const },
      title: sessionId, state, revision: 1, created_at_unix_ms: 100, updated_at_unix_ms: 100,
      capabilities: { send: state === "open", rename: state === "open", close: state === "open" },
    })), next_cursor: null,
  }));
  const queries: BeichenCitationRequest[] = [];
  const pageScopes: unknown[] = [];
  const navigations: unknown[] = [];
  const external: unknown[] = [];
  mockIPC((command, args) => {
    if (command === "beichen_conversation_citations") {
      const { request } = args as { request: BeichenCitationRequest };
      assert.deepEqual(args, { request: { workspace_id: request.workspace_id, session_id: request.session_id,
        request_id: request.request_id, text_sha256: request.text_sha256 } });
      queries.push(request);
      return read(request);
    }
    if (command === "conversation_open_external_url") external.push(args);
    if (command === "chat_browser_action" || command === "computer_use_preview_list") {
      const { request } = args as { request: { command_id: string; trace: unknown; protocol_version: unknown;
        payload: { action: string; payload?: { session?: unknown; action?: { action: string; payload?: { view_key: string } } } } } };
      const operation = request.payload.payload?.action;
      const action = operation?.action ?? request.payload.action;
      if (action === "open_native_conversation") pageScopes.push(request.payload.payload?.session);
      if (action === "create") navigations.push(operation?.payload);
      const data = command === "computer_use_preview_list" ? [] :
        action === "open_native_conversation" ? { kind: "opened", page_id: `page-${pageScopes.length}` } :
        action === "close_page" ? { kind: "closed" } :
        action === "document_offers" || action === "public_page_offers" ? { kind: action, offers: [] } :
        { kind: "projection", used: 0, capacity: 5, created_id: action === "create" ? "created-tab" : null,
          view_keys: { "created-tab": operation?.payload?.view_key },
          snapshot: { schema_version: 1, scope: "local_personal", instances: [], blocked_popups: [] } };
      return { command_id: request.command_id, trace: request.trace, protocol_version: request.protocol_version,
        outcome: { status: "succeeded", data } };
    }
    return null;
  }, { shouldMockEvents: true });

  const noop = async () => {};
  const props: ConversationWindowSurfaceProps = {
    nativeBrowserAvailable: true,
    workspacePage: { schema_version: 1, workspace_id: workspaceId, display_name: "Personal fixture", kind: "local_personal",
      fixed_modules: [], components: [], missing_components: [] },
    modeStatus: { mode: "personal", revision: 0, capability_policy: {
      desktop_workspace: true, personal_workspace: true, workspace_client: true, personal_device_service: true,
      personal_browser: true, personal_beichen: true, circle_service: false, member_registration: false,
      server_forum: false, service_gateway: false,
    } },
    serverRuntimes: createAuthenticatedServerRuntimeBundle("citation-fixture", async () => { throw new Error("No external IPC"); }),
    aiActivityContext: { projection: { schema_version: 1, surface: { kind: "desktop", surface_id: "fixture", title: "Fixture" },
      workspace: null, component: null, selection: null, available_capabilities: [], fields: [] }, authorized_objects: [] },
    aiConversation: { state: initialAiFloatingState, nativeDirectoryReadyWorkspaceId: workspaceId, dispatch: () => {},
      onSend: noop, onVoiceCaptured: noop, onRespondInteraction: noop, onLoadOlderMessages: noop, onRefreshAppearance: noop,
      onCancel: noop, onPickAttachments: noop, onDropPaths: noop, onRemoveAttachment: noop, onSaveAttachment: noop },
  };
  t.after(async () => {
    await act(async () => root.unmount());
    clearMocks();
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, key);
      else Object.defineProperty(globalThis, key, descriptor);
    }
  });
  const render = (children: ReactNode) => act(async () => { root.render(children); });
  const show = (state: AiFloatingState, options: Partial<ConversationWindowSurfaceProps> = {}, epoch = 0, verified = true) =>
    render(<ConversationWindowSurface {...props} {...options} aiConversation={{ ...props.aiConversation, state,
      sessionDirectoryEpoch: epoch, nativeDirectoryReadyWorkspaceId: verified ? workspaceId : null }} />);
  const click = async (selector: string, index = 0) => {
    const button = doc.querySelectorAll<HTMLButtonElement>(selector)[index];
    assert.ok(button, selector);
    await act(async () => button.click());
  };
  const numbers = () => [...doc.querySelectorAll(citationButton)].map((button) => button.textContent);
  const enter = () => click('.conversation-module__contact[title="北辰中枢"]');
  return { doc, queries, navigations, pageScopes, external, show, enter, click, numbers, render, props };
}

test("only the retained native terminal block becomes numbered and opens in the same scoped browser", async (t) => {
  const clickRead = deferred<unknown>();
  t.after(async () => { await act(async () => clickRead.resolve(both)); });
  let reading: unknown = both;
  const host = await mount(t, () => reading);
  const id = requestId(1);
  const body = `\u6b63\u6587\u{1f642}\r\n**${mark(first)}** ${mark(second)} ${mark(first)} ${mark(missing)} ` +
    `\`${mark(code)}\` [plain link](https://example.test/not-a-source)  `;
  const progress: BeichenConversationUpdate["progress"] = { item_id: "tool", kind: "tool_result", state: "completed",
    label: "Public read", detail: null };
  const makeUpdate = (kind: BeichenConversationUpdate["kind"], sidecar_sequence: number | null,
    fields: Partial<BeichenConversationUpdate> = {}): BeichenConversationUpdate => ({ request_id: id, sidecar_sequence,
      kind, text: null, code: null, attachment: null, progress: null, ...fields });
  const draft = makeUpdate("delta", 1, { text: `Provisional ${mark(first)}` });
  const tool = makeUpdate("status", 2, { progress });
  const final = makeUpdate("delta", 3, { text: ` \r\n\t\n${body}` });
  const end = makeUpdate("completed", null);
  const start = aiFloatingReducer(stored(firstSession, []), { type: "ai.request_started", requestId: id,
    sessionId: firstSession, text: `user ${mark(first)}`, attachments: [] });
  const append = (state: AiFloatingState, update: BeichenConversationUpdate) =>
    aiFloatingReducer(state, { type: "ai.conversation_update", update });
  const pending = [draft, tool, final].reduce(append, start);
  await host.show(pending);
  await host.enter();
  assert.deepEqual(host.queries, []);
  const waiting = append(pending, end);
  await host.show(waiting);
  assert.deepEqual(host.queries, [], "a completion event without its ordered terminal receipt is not enough");
  const finished = aiFloatingReducer(waiting, { type: "ai.terminal_delivery_received", delivery: { delivery_id: id,
    session_id: firstSession, user_text: "question", attachments: [], created_at_unix_ms: 1, updates: [draft, tool, final, end] } });
  await host.show(finished);
  const expected = anchor(firstSession, id, body);
  assert.deepEqual(host.queries, [expected]);
  assert.deepEqual(host.numbers(), ["1", "2", "1"]);
  assert.ok(host.doc.querySelector(`strong > ${citationButton}`));
  assert.ok(host.doc.querySelector(`code`)?.textContent?.includes(mark(code)));
  assert.ok(host.doc.querySelector('[role="link"][title="https://example.test/not-a-source"]'));
  assert.deepEqual(host.navigations, []);
  await host.show({ ...finished, draft: "unrelated composing", messages: [...finished.messages, historyRow(requestId(2), [textBlock("no references")])] });
  assert.deepEqual(host.queries, [expected], "unrelated renders and new text do not reread a stable anchor");
  reading = clickRead.promise;
  await host.click(citationButton, 1);
  assert.equal(host.doc.querySelectorAll<HTMLButtonElement>(citationButton)[1]?.disabled, true);
  assert.equal(host.doc.querySelectorAll<HTMLButtonElement>(citationButton)[0]?.disabled, false);
  await host.click(citationButton, 0);
  assert.deepEqual(host.queries, [expected, expected]);
  assert.deepEqual(host.navigations, []);
  await act(async () => clickRead.resolve(both));
  assert.deepEqual(host.queries, [expected, expected], "another source in the same answer cannot queue a second open");
  assert.deepEqual(host.navigations, [{ view_key: conversationSessionKey(target(firstSession)), initial_url: secondUrl }]);
  assert.deepEqual(host.pageScopes, [target(firstSession)]);
  assert.deepEqual(host.external, []);
  assert.ok(host.doc.querySelector('[data-view="browser"]'));
});

test("only eligible native assistant history requests evidence; preview, tool and non-answer text stay inert", async (t) => {
  const host = await mount(t, () => single);
  const answer = `answer ${mark(first)}`;
  const quoted = `\`${mark(first)}\`\n\n\`\`\`md\n${mark(first)}\n\`\`\`\n\n[${mark(first)}](https://example.test/ordinary)`;
  const subagent: AiConversationBlock = { kind: "subagent", subagent: { id: "tool", toolName: "delegate", task: answer, state: "completed" } };
  const stopped: AiConversationBlock = { kind: "progress", progress: { id: "cancelled", kind: "thinking", state: "completed",
    cancelled: true, label: "Stopped", detail: null } };
  const processing: AiConversationBlock = { kind: "progress", progress: { id: "running", kind: "thinking", state: "running",
    label: "Thinking", detail: null } };
  const rows = [
    historyRow(requestId(1), [textBlock(quoted)]),
    historyRow(requestId(2), [textBlock(answer)], { role: "user" }),
    historyRow(requestId(3), [textBlock(answer)], { role: "system" }),
    historyRow(requestId(4), [textBlock(answer)], { errorCode: "beichen.request_failed" }),
    historyRow(requestId(5), [textBlock(answer), stopped]),
    historyRow(requestId(6), [textBlock(answer)], { id: "previous-draft" }),
    historyRow(requestId(6), [textBlock("Final text without references")]),
    historyRow(requestId(7), [subagent, textBlock("Answer without references")]),
    historyRow("onebot-qq-foreign-request", [textBlock(answer)]),
    historyRow(requestId(8), [textBlock(answer)], { id: "pending" }),
    { id: "not-confirmed", requestId: requestId(9), role: "assistant" as const, blocks: [textBlock(answer)], attachments: [] },
    historyRow(requestId(10), [textBlock("https://example.test/plain")]),
    historyRow(requestId(11), [processing, textBlock(answer)]),
  ];
  const state = { ...stored(firstSession, rows), pendingRequestIds: [requestId(8)], activeRequestId: requestId(8) };
  await host.show(state);
  await host.enter();
  assert.deepEqual(host.queries, []);
  assert.deepEqual(host.numbers(), []);
  const eligible = stored(firstSession, [historyRow(requestId(12), [textBlock(answer)])]);
  await host.show(eligible, {}, 0, false);
  assert.deepEqual(host.queries, [], "the native directory owner is not verified");
  await host.show(eligible, { nativeBrowserAvailable: false });
  assert.deepEqual(host.queries, [], "there is no scoped viewer to open a reference in");
  await host.show(eligible, { workspacePage: { ...host.props.workspacePage, kind: "trusted_device" } });
  assert.deepEqual(host.queries, [], "remote Beichen is not the local owner transcript");
  await host.render(<AiConversationSurface displayOnly state={eligible} />);
  assert.deepEqual(host.queries, [], "loaded preview is not the owner conversation");
  assert.deepEqual(host.numbers(), []);
  await host.show(eligible);
  await host.enter();
  assert.deepEqual(host.queries, [anchor(firstSession, requestId(12), answer)], "a marked cold history row in the local view is eligible");
  assert.deepEqual(host.numbers(), ["1"]);
});

test("reopening rereads the exact credential and retiring an async selection never opens or preserves a number", async (t) => {
  const discovery = deferred<unknown>();
  const clickRead = deferred<unknown>();
  t.after(async () => { await act(async () => { discovery.resolve(single); clickRead.resolve(single); }); });
  let reading: unknown = discovery.promise;
  const id = requestId(1);
  const body = `Reported ${mark(first)}`;
  const host = await mount(t, (request) => request.session_id === firstSession && request.request_id === id ? reading : noCitations);
  const row = historyRow(id, [textBlock(body)]);
  const history = stored(firstSession, [row]);
  await host.show(history);
  await host.enter();
  assert.deepEqual(host.queries, [anchor(firstSession, id, body)]);
  await host.show(stored(secondSession, [row]));
  assert.deepEqual(host.queries, [anchor(firstSession, id, body)]);
  await act(async () => discovery.resolve(single));
  assert.deepEqual(host.queries, [anchor(firstSession, id, body), anchor(secondSession, id, body)]);
  assert.deepEqual(host.numbers(), []);

  reading = single;
  await host.show(history);
  assert.deepEqual(host.numbers(), ["1"]);
  await host.show(stored(firstSession, [{ ...row, requestId: requestId(2) }]));
  assert.deepEqual(host.queries.at(-1), anchor(firstSession, requestId(2), body));
  assert.deepEqual(host.numbers(), [], "even the same message DOM key and text do not share another turn's receipt");
  await host.show(history);
  assert.deepEqual(host.numbers(), ["1"]);

  reading = clickRead.promise;
  await host.click(citationButton);
  assert.equal(host.doc.querySelector<HTMLButtonElement>(citationButton)?.disabled, true);
  reading = noCitations;
  await host.show(history, {}, 1);
  assert.deepEqual(host.numbers(), []);
  await act(async () => clickRead.resolve(single));
  assert.deepEqual(host.navigations, []);

  reading = single;
  await host.show(history, { active: false }, 1);
  assert.deepEqual(host.numbers(), []);
  await host.show(history, {}, 1);
  assert.deepEqual(host.numbers(), ["1"]);
  reading = { citations: [{ source_ref: first, url: secondUrl }] };
  await host.click(citationButton);
  assert.deepEqual(host.numbers(), [], "a changed destination does not receive the old reference");
  assert.deepEqual(host.navigations, []);

  reading = single;
  await host.show(history, {}, 2);
  assert.deepEqual(host.numbers(), ["1"]);
  reading = noCitations;
  await host.click(citationButton);
  assert.deepEqual(host.numbers(), [], "revocation removes the number rather than opening the model text");
  assert.deepEqual(host.navigations, []);
  assert.deepEqual(host.external, []);
});

test("cold citation rows share native admission and retire queued lookups and clicks on a switch", async (t) => {
  const cold = deferred<unknown>();
  const retiring = deferred<unknown>();
  t.after(async () => { await act(async () => { cold.resolve(single); retiring.resolve(noCitations); }); });
  const coldFirst = requestId(21), coldSecond = requestId(22), ready = requestId(23);
  const retiringRead = requestId(24), retiringRow = requestId(25), currentRow = requestId(26);
  const body = `Reported ${mark(first)}`;
  const history = (session: string, ...requests: string[]) => stored(session,
    requests.map((id) => historyRow(id, [textBlock(body)])));
  let occupied = false;
  let collisions = 0;
  const host = await mount(t, async (request) => {
    if (occupied) {
      collisions++;
      throw new Error("beichen.conversation_session_busy");
    }
    occupied = true;
    try {
      if (request.request_id === coldFirst) return await cold.promise;
      if (request.request_id === retiringRead) {
        await retiring.promise;
        throw new Error("beichen.conversation_session_busy");
      }
      return single;
    } finally {
      occupied = false;
    }
  });
  const firstRead = anchor(firstSession, coldFirst, body), secondRead = anchor(firstSession, coldSecond, body);
  const beforeSwitch = [firstRead, secondRead, anchor(secondSession, ready, body), anchor(secondSession, retiringRead, body)];
  await host.show(history(firstSession, coldFirst, coldSecond));
  await host.enter();
  assert.deepEqual(host.queries, [firstRead]);
  assert.deepEqual(host.numbers(), []);
  await act(async () => cold.resolve(single));
  assert.deepEqual(host.queries, [firstRead, secondRead]);
  assert.deepEqual(host.numbers(), ["1", "1"], "both independent cold rows resolve through a single-slot native IPC");

  await host.show(history(secondSession, ready, retiringRead, retiringRow));
  assert.deepEqual(host.queries, beforeSwitch);
  assert.deepEqual(host.numbers(), ["1"]);
  await host.click(citationButton);
  assert.deepEqual(host.queries, beforeSwitch, "click rechecks share the history admission queue");
  assert.equal(host.doc.querySelector<HTMLButtonElement>(citationButton)?.disabled, true);
  await host.show(history(firstSession, currentRow));
  assert.deepEqual(host.queries, beforeSwitch);
  await act(async () => retiring.resolve(noCitations));
  assert.deepEqual(host.queries, [...beforeSwitch, anchor(firstSession, currentRow, body)],
    "neither the old queued row nor its click dispatches, and the IPC error does not block the new view");
  assert.deepEqual(host.numbers(), ["1"]);
  assert.deepEqual(host.navigations, []);
  assert.equal(collisions, 0);
  assert.equal(occupied, false);
});

test("the native projection is exact, bounded, and fails closed on malformed URL or receipt", async (t) => {
  let response: unknown = both;
  const host = await mount(t, () => response);
  const request = anchor(firstSession, requestId(1), mark(first));
  const projection = await readNativeBeichenCitations(request, () => true);
  assert.ok(projection);
  assert.deepEqual([...projection], [[second, secondUrl], [first, firstUrl]]);
  for (const invalid of [
    { citations: single.citations, extra: true },
    { citations: [...single.citations, ...single.citations] },
    { citations: [{ ...single.citations[0], source_ref: first + "\n" }] },
    { citations: [{ ...single.citations[0], text: "unneeded body" }] },
    { citations: Array.from({ length: 17 }, (_, index) => ({ source_ref: `web-source:${digest(String(index))}`, url: firstUrl })) },
    ...["http://example.test/a", "https://example.test/a?", "https://example.test/a#", "https://someone@example.test/a",
      "https://example.test:8443/a", "https://EXAMPLE.test/a", "https://localhost/a", "https://app.tauri.localhost/a",
      `https://example.test/${"a".repeat(2048)}`].map((url) => ({ citations: [{ source_ref: first, url }] })),
  ]) {
    response = invalid;
    await assert.rejects(readNativeBeichenCitations(request, () => true), /beichen\.conversation_citations_invalid/u);
  }
  assert.deepEqual(host.navigations, []);
});
