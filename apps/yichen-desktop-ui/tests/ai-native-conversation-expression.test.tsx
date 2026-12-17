import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act, useReducer, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import type { BeichenConversationUpdate } from "../../../.tmp/yichen-contracts/index.js";
import { aiFloatingReducer, initialAiFloatingState, isWholeNativeHistoryBody, messageText, projectNativeVisibleText,
  type AiConversationAttachment, type AiConversationBlock, type AiConversationMessage,
  type AiFloatingState } from "../src/ai/ai-floating-state.js";
import { ConversationTargets } from "../src/ai/conversation-targets.js";
import { ConversationMarkdown } from "../src/ai/conversation-markdown.js";
import type { NativeVisibleText } from "../src/ai/native-conversation-visible-text.js";
import { AiConversationSurface, type AiConversationSurfaceProps } from "../src/ui/ai-floating-layer.js";

const scope = "native-owner";
const workspaceId = "a".repeat(32);
const sessionId = "b".repeat(32);
const requestId = "public-response";
const fence = '```yc1\n{"type":"sum","inputs":[["英语",55,0,100]],"target":60}\n```';
const answer = `前文🙂\n\n${fence}\n\n后文`;
const widget = /class="yc-widget yc-widget--sum"/u;
const permissions = {
  nativeSessionVerified: true,
  visibleConversationContext: { workspaceId, ownership: undefined },
};
const noopProps = {
  activityContext: {
    projection: {
      schema_version: 1,
      surface: { kind: "full_page", surface_id: "conversation", title: "Dialogue" },
      workspace: null,
      component: null,
      selection: null,
      available_capabilities: [],
      fields: [],
    },
    authorized_objects: [],
  },
  richMediaEnabled: false,
  dispatch: () => {},
  onSend: async () => {},
  onVoiceCaptured: async () => {},
  onRespondInteraction: async () => {},
  onLoadOlderMessages: async () => {},
  onRefreshAppearance: () => {},
  onCancel: async () => {},
  onPickAttachments: async () => {},
  onDropPaths: async () => {},
  onRemoveAttachment: async () => {},
  onSaveAttachment: async () => {},
} satisfies Omit<AiConversationSurfaceProps, "state">;

function start(text = "question"): AiFloatingState {
  return aiFloatingReducer({ ...initialAiFloatingState, historyScope: scope }, {
    type: "ai.request_started", requestId, sessionId, text, attachments: [],
  });
}

function update(kind: BeichenConversationUpdate["kind"], sequence: number | null,
  fields: Partial<BeichenConversationUpdate> = {}): BeichenConversationUpdate {
  return { request_id: requestId, sidecar_sequence: sequence, kind, text: null, code: null,
    attachment: null, progress: null, ...fields };
}

function live(state: AiFloatingState, ...updates: BeichenConversationUpdate[]) {
  return updates.reduce((current, item) => aiFloatingReducer(current, { type: "ai.conversation_update", update: item }), state);
}

function deliver(state: AiFloatingState, ...updates: BeichenConversationUpdate[]) {
  return aiFloatingReducer(state, {
    type: "ai.terminal_delivery_received", delivery: {
      delivery_id: requestId, session_id: sessionId, user_text: "question", attachments: [],
      created_at_unix_ms: 1, updates,
    },
  });
}

function markup(state: AiFloatingState, props: Partial<AiConversationSurfaceProps> = {}) {
  return renderToStaticMarkup(<AiConversationSurface {...noopProps} {...permissions} state={state} {...props} />);
}

test("Beichen waits for the ordered receipt, restores a missing fragment and does not duplicate an expression", () => {
  const offsets = [answer.indexOf("🙂") + 1, answer.indexOf("yc1") + 2];
  const first = update("delta", 1, { text: answer.slice(0, offsets[0]) });
  const second = update("delta", 3, { text: answer.slice(offsets[0], offsets[1]) });
  const third = update("delta", 4, { text: answer.slice(offsets[1]) });
  const completed = update("completed", null);
  const partial = live(start(), first, third, third, completed);
  assert.doesNotMatch(markup(partial), widget);
  const finished = deliver(partial, first, second, third, completed);
  assert.equal(messageText(finished.messages.at(-1)!), answer);
  const repeated = deliver(finished, first, second, third, completed);
  const html = markup(repeated);
  assert.match(html, /前文🙂[\s\S]*yc-widget--sum[\s\S]*后文/u);
  assert.equal(html.split("yc-widget--sum").length - 1, 1);
  assert.deepEqual(repeated.messages, finished.messages);
  assert.match(markup(finished, { nativeSessionVerified: false }), /conversation-markdown__language">yc1/u);
  assert.doesNotMatch(markup(finished, { repairMode: true }), widget);
  assert.doesNotMatch(renderToStaticMarkup(<AiConversationSurface displayOnly state={finished} />), widget);
});

test("a suffix, a cross-block fence and an interrupted output do not turn into controls", () => {
  const outerOpen = update("delta", 1, { text: "````md\n" });
  const suffix = update("delta", 2, { text: `${fence}\n\`\`\`\`` });
  const terminal = update("completed", null);
  const missingHead = live(start(), suffix);
  assert.doesNotMatch(markup(missingHead), widget);
  assert.doesNotMatch(markup(deliver(missingHead, outerOpen, suffix, terminal)), widget);

  const open = update("delta", 1, { text: fence.slice(0, -3) });
  const crossed = update("status", 2, { progress: { item_id: "tool-a", kind: "tool_result", state: "completed",
    label: "Tool result", detail: fence } });
  const close = update("delta", 3, { text: "```" });
  const crossedView = markup(deliver(start(fence), open, crossed, close, terminal));
  assert.match(crossedView, /Tool result/u);
  assert.doesNotMatch(crossedView, widget);
  const whole = update("delta", 1, { text: fence });
  for (const end of [update("cancelled", null), update("failed", null, { code: "beichen.request_failed" }),
    update("completed", null, { completion_reason: "later_same_path_input" })]) {
    assert.doesNotMatch(markup(deliver(start(), whole, end)), widget);
  }
});

test("history uses each proven public ordered row, not legacy text, clipped rows or user/system content", () => {
  const whole = [{ kind: "text", text: answer }] as const;
  const archived = (id: string, role: AiConversationMessage["role"], orderedBlockCount: number,
    blocks: ReadonlyArray<AiConversationBlock>): AiConversationMessage => ({
    id, requestId, role, blocks, attachments: [], createdAtUnixMs: 1,
    ...(isWholeNativeHistoryBody(role, answer, orderedBlockCount, blocks, []) ? { nativePublicBody: true } : {}),
  });
  const archive = [
    archived(`${requestId}:assistant`, "assistant", 1, whole),
    archived("legacy-text-only", "assistant", 0, whole),
    archived("truncated-archive", "assistant", 1, [{ kind: "text", text: fence }]),
    archived("missing-block", "assistant", 2, whole),
    ...(["user", "system"] as const).map((role) => archived(role, role, 1, whole)),
  ];
  assert.deepEqual(archive.map((row) => row.nativePublicBody), [true, undefined, undefined, undefined, undefined, undefined]);
  const state = aiFloatingReducer(start(), { type: "ai.history_messages_loaded", sessionId, messages: archive,
    nextCursor: 1, prepend: true });
  const html = markup(state);
  assert.equal(html.split("yc-widget--sum").length - 1, 1);
  assert.match(html, /加载更早的 30 条/u);
  assert.doesNotMatch(markup(state, { readOnly: true }), /针对这项追问/u);
});

async function mount(t: TestContext, extraGlobals: Record<string, unknown> = {}) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://native-dialogue.invalid/" });
  const doc = dom.window.document as Document;
  const globals = { window: dom.window, document: doc, HTMLElement: dom.window.HTMLElement,
    HTMLButtonElement: dom.window.HTMLButtonElement, navigator: dom.window.navigator, IS_REACT_ACT_ENVIRONMENT: true,
    ...extraGlobals };
  const old = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of old) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  });
  return { doc, dom, render: (children: ReactNode) => act(async () => root.render(children)) };
}

async function expressionMenu(surface: Element) {
  const doc = surface.ownerDocument;
  await act(async () => {
    surface.dispatchEvent(new doc.defaultView!.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2 }));
  });
  const menu = doc.querySelector('body > [role="menu"]');
  assert.ok(menu, "the Expression menu is rendered outside the message");
  return [...menu.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]')];
}

async function dismissExpressionMenu(item: HTMLButtonElement) {
  const doc = item.ownerDocument;
  await act(async () => {
    item.dispatchEvent(new doc.defaultView!.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }));
  });
  assert.equal(doc.querySelector('body > [role="menu"]'), null);
}

test("the expression menu appends only its summary to the existing native draft", async (t) => {
  const { doc, render } = await mount(t);
  const finished = deliver(start(), update("delta", 1, { text: answer }), update("completed", null));
  const staged = { ...finished, draft: "我的草稿\n", pendingAttachments: [attachment("file")] };
  let sends = 0;
  function View({ readOnly = false }: { readOnly?: boolean }) {
    const [state, dispatch] = useReducer(aiFloatingReducer, staged);
    return <AiConversationSurface {...noopProps} {...permissions} state={state} dispatch={dispatch} readOnly={readOnly}
      onSend={async () => { sends += 1; }} />;
  }
  await render(<View />);
  const expression = doc.querySelector(".yc-expression");
  assert.ok(expression);
  assert.equal(expression.querySelector('[role="toolbar"], button[aria-label="针对这项追问"]'), null);
  assert.equal(doc.querySelector('body > [role="menu"]'), null);
  for (let i = 0; i < 2; i++) {
    const follow = (await expressionMenu(expression)).find((item) => item.textContent === "针对这项追问");
    assert.ok(follow);
    await act(async () => follow.click());
    assert.equal(doc.querySelector('body > [role="menu"]'), null);
  }
  const draft = doc.querySelector("textarea")?.value ?? "";
  assert.match(draft, /^我的草稿\n\n关于上文/u);
  assert.equal(draft.split("关于上文").length - 1, 2);
  assert.doesNotMatch(draft, /native-owner|public-response|yc1/u);
  assert.match(doc.querySelector('[aria-label="待发送附件"]')?.textContent ?? "", /fixture.txt/u);
  assert.equal(sends, 0);
  assert.equal(aiFloatingReducer(staged, { type: "ai.expression_follow_up", scope, sessionId: "other-session", summary: "late" }), staged);
  await render(<View readOnly />);
  const readOnlyExpression = doc.querySelector(".yc-expression");
  assert.ok(readOnlyExpression);
  const readOnlyCommands = await expressionMenu(readOnlyExpression);
  assert.ok(readOnlyCommands.some((item) => item.textContent === "放大"));
  assert.ok(!readOnlyCommands.some((item) => item.textContent === "针对这项追问"));
});

test("the native live view paints one closed expression before final and discards late scoped previews", async (t) => {
  const { doc, dom, render } = await mount(t);
  Object.defineProperty(doc, "visibilityState", { configurable: true, value: "visible" });
  const detached: string[] = [];
  const subscriptions: { viewId: string; channelId: number; index: number }[] = [];
  let pending: NativeVisibleText | Promise<NativeVisibleText> | null = null;
  let cancels = 0;
  mockIPC((command, args) => {
    if (command === "beichen_visible_text_subscribe") {
      const input = args as { viewId: string; workspaceId: string; sessionId: string; channel: { id: number } };
      assert.equal(input.workspaceId, workspaceId);
      assert.equal(input.sessionId, sessionId);
      assert.match(input.viewId, /^[0-9a-f]{32}$/u);
      subscriptions.push({ viewId: input.viewId, channelId: input.channel.id, index: 0 });
    }
    if (command === "beichen_visible_text_read") {
      assert.equal((args as { viewId: string }).viewId, subscriptions.at(-1)?.viewId);
      return pending;
    }
    if (command === "beichen_visible_text_unsubscribe") detached.push((args as { viewId: string }).viewId);
    return null;
  }, { shouldMockEvents: true });
  const runId = `run_${"1".repeat(32)}`;
  const frame = (sequence: number, text: string, fields: Partial<NativeVisibleText> = {}): NativeVisibleText => ({
    sequence, text, request_id: requestId, run_id: runId, attempt_id: "first:1", prior_text_utf16: 0, ...fields,
  });
  const publish = (snapshot: NativeVisibleText | Promise<NativeVisibleText>) => act(async () => {
    pending = snapshot;
    const listener = subscriptions.at(-1)!;
    dom.window.__TAURI_INTERNALS__.runCallback(listener.channelId, { index: listener.index++, message: null });
  });
  const view = (state: AiFloatingState, props: Partial<AiConversationSurfaceProps> = {}) =>
    <AiConversationSurface {...noopProps} {...permissions} state={state} {...props}
      onCancel={async () => { cancels += 1; }} />;
  const rowText = (request = requestId) => doc.querySelector(`[data-message-id="${request}:assistant"]`)?.textContent ?? "";
  const currentWidget = () => doc.querySelector(".yc-widget--sum");
  const active = live(start(), update("started", null));
  try {
    await render(view(active, { nativeSessionVerified: false }));
    assert.equal(subscriptions.length, 0);
    await render(view(active));
    assert.equal(subscriptions.length, 1);
    await publish(frame(1, "retired first draft"));
    assert.match(rowText(), /retired first draft/u);
    await publish(frame(2, ""));
    assert.doesNotMatch(rowText(), /retired first draft/u);
    await publish(frame(3, "前文🙂", { attempt_id: "first:2" }));
    await publish(frame(4, "wrong run", { run_id: `run_${"2".repeat(32)}` }));
    await publish(frame(1, "old attempt"));
    assert.match(rowText(), /前文🙂/u);
    assert.doesNotMatch(rowText(), /wrong run|old attempt/u);
    await publish(frame(5, `前文🙂\n\n${fence}\n\n`, { attempt_id: "first:2" }));
    const closed = currentWidget();
    assert.ok(closed, "a closed widget must render before the authoritative output");
    const expression = closed.closest(".yc-expression");
    assert.ok(expression);
    const input = closed.querySelector<HTMLInputElement>("input")!;
    assert.ok(input);
    await act(async () => {
      input.value = "62";
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    assert.equal(active.messages.some((row) => row.id === `${requestId}:assistant`), false);
    const liveMenu = await expressionMenu(expression);
    assert.deepEqual(liveMenu.map((item) => item.textContent), ["放大"]);
    await dismissExpressionMenu(liveMenu[0]!);
    await publish(frame(6, answer, { attempt_id: "first:2" }));
    assert.equal(currentWidget(), closed);
    assert.match(rowText(), /后文/u);

    const body = update("delta", 1, { text: answer });
    const completed = update("completed", null);
    const beforeReceipt = live(active, body, completed);
    await render(view(beforeReceipt));
    assert.equal(currentWidget(), closed);
    const waitingMenu = await expressionMenu(expression);
    assert.deepEqual(waitingMenu.map((item) => item.textContent), ["放大"]);
    await dismissExpressionMenu(waitingMenu[0]!);
    const confirmed = deliver(beforeReceipt, body, completed);
    await render(view(confirmed));
    assert.equal(currentWidget(), closed);
    assert.equal(input.value, "62");
    assert.match(closed.textContent ?? "", /62/u);
    const confirmedMenu = await expressionMenu(expression);
    const follow = confirmedMenu.find((item) => item.textContent === "针对这项追问");
    assert.ok(follow);
    await dismissExpressionMenu(follow);
    assert.equal(rowText().split("前文").length - 1, 1);
    assert.equal(rowText().split("后文").length - 1, 1);

    const nextId = "next-response";
    const nextRequest = live(aiFloatingReducer(confirmed, {
      type: "ai.request_started", requestId: nextId, sessionId, text: "next", attachments: [],
    }), update("started", null, { request_id: nextId }));
    await render(view(nextRequest));
    await publish(frame(1, "next draft", { request_id: nextId }));
    assert.match(rowText(nextId), /next draft/u);
    const stop = doc.querySelector<HTMLButtonElement>('button[aria-label="停止生成"]');
    assert.ok(stop);
    await act(async () => stop.click());
    await publish(frame(2, "late after cancellation", { request_id: nextId }));
    assert.doesNotMatch(rowText(nextId), /draft|late/u);

    const closingId = "closing-response";
    const closing = live(aiFloatingReducer(nextRequest, {
      type: "ai.request_started", requestId: closingId, sessionId, text: "closing", attachments: [],
    }), update("started", null, { request_id: closingId }));
    await render(view(closing));
    let resolveLate!: (snapshot: NativeVisibleText) => void;
    await publish(new Promise((resolve) => { resolveLate = resolve; }));
    await render(view(closing, { active: false }));
    await act(async () => resolveLate(frame(1, "late after detach", { request_id: closingId })));
    assert.deepEqual(detached, [subscriptions[0]?.viewId]);
    assert.doesNotMatch(rowText(closingId), /late after detach/u);
    assert.equal(cancels, 1, "closing only detaches the view, not the Run");
  } finally {
    await render(null);
    clearMocks();
  }
});

test("live Markdown cannot expose invalid expression source or activate code, links or media", () => {
  const source = ["[external link](https://example.invalid/)", "```ts\nconst shown = true;\n```",
    '```yc1\n{"type":"sum","inputs":"private-invalid-source"}\n```',
    '```yc1\n{"type":"media","ref":"att_11111111111111111111111111111111"}\n```', "after"].join("\n\n");
  const media = new Map([["att_11111111111111111111111111111111", <span>resolved-private-media</span>]]);
  const html = renderToStaticMarkup(<ConversationMarkdown text={source}
    expression={{ identity: "native-live", streaming: true, media }} />);
  assert.match(html, /external link[\s\S]*const shown = true;[\s\S]*after/u);
  assert.doesNotMatch(html, /<a\b|href=|复制代码|private-invalid-source|resolved-private-media/u);
});

test("a later live body reconciles with the canonical native response separator", () => {
  const priorText = "Looking 🙂.";
  const prior = live(start(), update("started", null), update("delta", 1, { text: priorText }));
  const snapshot = { request_id: requestId, run_id: `run_${"1".repeat(32)}`, attempt_id: "new:1", sequence: 2,
    prior_text_utf16: priorText.length, text: answer };
  const preview = projectNativeVisibleText(prior, snapshot);
  assert.ok(preview);
  assert.equal(messageText(preview.messages.at(-1)!), `${priorText}\n\n${answer}`);
  assert.equal(messageText(prior.messages.at(-1)!), priorText);
  const canonical = live(prior, update("delta", 2, { text: "\n\n" }), update("delta", 3, { text: answer }));
  assert.equal(projectNativeVisibleText(canonical, snapshot)?.messages, canonical.messages);
});

function attachment(kind: AiConversationAttachment["mediaKind"]): AiConversationAttachment {
  const ext = { image: "png", audio: "wav", video: "mp4", file: "txt" }[kind];
  return { attachmentId: `attachment-${kind}`, transferId: `transfer-${kind}`, displayName: `fixture.${ext}`,
    mediaKind: kind, mimeType: `${kind === "file" ? "text" : kind}/${kind === "file" ? "plain" : ext}`,
    sizeBytes: 2, temporary: false, capabilities: ["save_as"] };
}

test("native media moves the original delivery once, never from a quoted example or another response", () => {
  const ref = "att_" + "a".repeat(32);
  const image = { ...attachment("image"), attachmentId: ref };
  const marker = ["```yc1", JSON.stringify({ type: "media", ref }), "```"].join("\n");
  const render = (text: string, item = image) => markup({ ...start(), messages: [{
    requestId, id: requestId + ":assistant", role: "assistant", nativePublicBody: true, attachments: [item],
    blocks: [{ kind: "text", text }, { kind: "attachment", attachment: item }],
  }] });
  const result = render(["前文", marker, "后文", marker].join("\n\n"));
  assert.match(result, /前文[\s\S]+conversation-inline-delivery[\s\S]+data-media-kind="image"[\s\S]+后文/u);
  assert.equal(result.split('data-media-kind="image"').length, 2);
  assert.doesNotMatch(render(marker, { ...image, attachmentId: "att_" + "b".repeat(32) }), /conversation-inline-delivery/u);
  assert.doesNotMatch(render("````markdown\n" + marker + "\n````"), /conversation-inline-delivery/u);
});

test("native delivered image/audio/video/file keep target identity and right-click Save As", async (t) => {
  const { doc, dom, render } = await mount(t);
  const media = (["image", "audio", "video", "file"] as const).map(attachment);
  const called: unknown[] = [];
  const saved: string[] = [];
  await render(<ConversationTargets.Provider value={{ fileAction: async (target, operation) => { called.push([target, operation]); } }}>
    <AiConversationSurface {...noopProps} {...permissions} state={{ ...start(), messages: [{
      id: `${requestId}:assistant`, requestId, role: "assistant", attachments: media,
      blocks: media.map((item) => ({ kind: "attachment", attachment: item })),
    }] }} onSaveAttachment={async (item) => { saved.push(item.attachmentId); }} />
  </ConversationTargets.Provider>);
  for (const item of media) {
    const card = doc.querySelector(`.conversation-native-attachment[data-media-kind="${item.mediaKind}"]`);
    assert.ok(card);
    for (const command of ["复制文件", "另存为"]) {
      await act(async () => card.dispatchEvent(new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
      const entry = [...doc.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]')].find((button) => button.textContent === command);
      assert.ok(entry, `${item.mediaKind}:${command}`);
      await act(async () => entry.click());
    }
  }
  assert.deepEqual(called, media.map((item) => [{ kind: "native", id: item.attachmentId, name: item.displayName, requestId }, "copy"]));
  assert.deepEqual(saved, media.map((item) => item.attachmentId));
});

test("native CU previews use one verified scope and fold into the owning reply before its body", async (t) => {
  const observed = new Set<Element>();
  class PreviewObserver {
    element: Element | null = null;
    observe(element: Element) { this.element = element; observed.add(element); }
    disconnect() { if (this.element !== null) observed.delete(this.element); }
  }
  const { doc, dom, render } = await mount(t, { isTauri: true, IntersectionObserver: PreviewObserver });
  const userOnly = "user-request";
  const systemOnly = "system-request";
  const receiptIds = [requestId, userOnly, systemOnly];
  const captured = Date.now();
  const listings: unknown[] = [];
  let readAttempts = 0;
  mockIPC((command, args) => {
    if (command === "computer_use_preview_read") readAttempts += 1;
    assert.equal(command, "computer_use_preview_list");
    const { request } = args as { request: { command_id: string; command: string; trace: unknown;
      protocol_version: unknown; payload: { scope: unknown } } };
    assert.equal(request.command, "computer_use.preview.list");
    listings.push(request.payload.scope);
    return { command_id: request.command_id, trace: request.trace, protocol_version: request.protocol_version,
      outcome: { status: "succeeded", data: receiptIds.map((id, index) => ({
        host: "beichen", request_id: id, preview_ref: String(index + 1).repeat(32),
        captured_at_unix_ms: captured, expires_at_unix_ms: captured + 300_000, available: true,
      })) } };
  }, { shouldMockEvents: true });
  const row = (id: string, role: AiConversationMessage["role"], request: string): AiConversationMessage => ({
    id, role, requestId: request, attachments: [], blocks: [{ kind: "text", text: id }],
  });
  const initialRows = [row("first-assistant", "assistant", requestId), row("user-only", "user", userOnly),
    row("system-only", "system", systemOnly)];
  const view = (messages: AiConversationMessage[], verified = true) => <AiConversationSurface {...noopProps} {...permissions}
    state={{ ...start(), messages }} nativeSessionVerified={verified} />;
  try {
    await render(view(initialRows));
    const initialLists = listings.length;
    assert.ok(initialLists > 0);
    assert.deepEqual(listings, Array.from({ length: initialLists }, () => ({ host: "beichen", workspace_id: workspaceId, session_id: sessionId })));
    await render(view([...initialRows, row("second-assistant", "assistant", requestId)]));
    assert.equal(listings.length, initialLists);
    const records = doc.querySelectorAll<HTMLDetailsElement>('[data-tool="computer-use-preview"]');
    assert.equal(records.length, 1);
    const record = records[0]!;
    assert.equal(record.dataset.requestId, requestId);
    assert.equal(record.closest("[data-message-id]")?.getAttribute("data-message-id"), "first-assistant");
    assert.equal(record.nextElementSibling?.textContent, "first-assistant");
    assert.equal(record.open, false);
    assert.equal(doc.querySelector(".computer-use-previews"), null);
    assert.equal(observed.size, 0);
    assert.equal(readAttempts, 0);
    const toggle = (open: boolean) => act(async () => {
      record.open = open;
      record.dispatchEvent(new dom.window.Event("toggle", { bubbles: true }));
    });
    await toggle(true);
    assert.ok(record.querySelector(".computer-use-previews"));
    assert.equal(observed.size, 1);
    await toggle(false);
    assert.equal(doc.querySelector(".computer-use-previews"), null);
    assert.equal(observed.size, 0);
    assert.equal(readAttempts, 0);
    await render(view(initialRows, false));
    assert.equal(doc.querySelector('[data-tool="computer-use-preview"]'), null);
    assert.equal(listings.length, initialLists);
  } finally {
    await render(null);
    clearMocks();
  }
});
