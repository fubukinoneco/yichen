import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { checkedInteractiveEventPage, createInteractiveConversationRuntime, interactiveConversationRuntime, type InteractiveAgent, type InteractiveApproval, type InteractiveApprovalDecision, type InteractiveConversationRuntime,
  type InteractiveEvent, type InteractiveSession as Session, type InteractiveTurn, type InteractiveTurnCommand, type InteractiveTurnReceipt } from "../src/platform/interactive-conversation-runtime.js";
import { InteractiveMessages, InteractiveTurnActivity } from "../src/modules/conversation/interactive-messages.js";
import { interactiveReadingAnchor, restoreInteractiveReadingAnchor } from "../src/modules/conversation/interactive-message-window.js";
import { InteractiveSession } from "../src/modules/conversation/interactive-session.js";
import { interactiveCompletedRounds, interactiveRoundWindow } from "../src/modules/conversation/interactive-rounds.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { emptyInteractiveTranscript, hasInteractiveWork, interactiveTurnKey, mergeInteractiveEvents, type InteractiveTranscriptRow } from "../src/modules/conversation/interactive-transcript.js";
import { checkedInteractiveContext } from "../src/platform/interactive-context.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { fixtureHistoryPage } from "./fixtures/session-history-fixture.js";

const id = (n: number) => n.toString(16).padStart(32, "0");
const ref = { turn_id: id(1), turn_epoch: id(2) };
const user = { ...ref, role: "user" as const, message_id: id(3), text: "Start the task", attachmentIds: [], complete: true, nextPart: 1 };
const child: InteractiveAgent = { agent_uid: id(4), display_name: "Known child", role: "research", state: "completed", turn_id: null };
const command = "workbench.common.conversation-engineering.run-command.v1";
const rows: readonly InteractiveTranscriptRow[] = [
  { kind: "message", key: "user", message: user },
  { kind: "reasoning", key: "reasoning", turn: ref, complete: false },
  { kind: "message", key: "progress", message: { ...user, role: "assistant", channel: "commentary", message_id: id(5), text: "Visible public progress" } },
  { kind: "tool", key: "cmd", tool: { ...ref, effect_id: id(7), descriptor_ref: command, state: "completed", command_exit_code: 1 } },
  { kind: "tool", key: "read", tool: { ...ref, effect_id: id(8), descriptor_ref: "fixture.read", state: "completed" } },
  { kind: "tool", key: "child", tool: { ...ref, effect_id: id(9), descriptor_ref: "workbench.common.conversation-agent.v1",
    state: "completed", child_agent_uid: child.agent_uid } },
  { kind: "message", key: "final", message: { ...user, role: "assistant", channel: "final_answer", message_id: id(6), item_id: id(6), text: "Final answer" } },
];

test("public commentary is visible during work and folds with finished tools after the answer; agents stay at their causal anchor", () => {
  const render = (state: InteractiveTurn["state"], confirmed = false) => {
    const turns = new Map([[interactiveTurnKey(ref), { ...ref, state, code: null,
      ...(confirmed ? { final_item_id: id(6), working_ms: 63_000 } : {}) }]]);
    return renderToStaticMarkup(<InteractiveMessages rows={rows} agents={[child]} turns={turns} rounds={interactiveCompletedRounds(rows, turns)} />);
  };
  const active = render("waiting_model");
  assert.match(active, /<article[^>]*data-channel="commentary"[^>]*>.*Visible public progress/u);
  assert.doesNotMatch(active, /模型推理|模型进度/u);
  assert.doesNotMatch(render("completed"), /<details[^>]*interactive-activity-group--round/u,
    "without an authoritative final, do not collapse earlier work");
  const done = render("completed", true);
  assert.match(done, /Start the task.*<details[^>]*interactive-activity-group[^>]*>.*用时 1 分钟 3 秒.*Visible public progress.*<\/details>.*Final answer/u);
  assert.match(done, /命令失败 · 退出码 1/u);
  assert.ok(done.indexOf("Known child") < done.indexOf("Final answer"));
  assert.equal(done.match(/Known child/gu)?.length, 1);
});

test("interrupted model text remains visible during a retry without masquerading as a final answer", () => {
  const preview = { ...user, role: "assistant" as const, channel: "final_answer" as const,
    message_id: id(5), text: "Previously visible fragment", complete: false };
  const turns = new Map([[interactiveTurnKey(ref), { ...ref, state: "waiting_model" as const, code: null }]]);
  const render = (nextPart: number) => renderToStaticMarkup(<InteractiveMessages turns={turns}
    rows={[{ kind: "message", key: "fragment", message: { ...preview, nextPart } }]} />);
  assert.match(render(0), /生成中/u);
  assert.match(render(1), /未完结.*Previously visible fragment/u);
  assert.doesNotMatch(render(1), /生成中|最终回答/u);
});

test("live turn activity distinguishes missing replies and specific model failures", () => {
  const turn: InteractiveTurn = { ...ref, state: "completed", code: null };
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={turn} hasFinalReply />), /data-completed="true".*已完成/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={turn} hasFinalReply={false} />), /data-completed="false".*未收到最终回复/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={{ ...turn, state: "failed", code: "llm.provider_response_failed" }}
    hasFinalReply={false} />), /data-error="true".*role="alert">模型响应无法使用/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={{ ...turn, state: "failed", code: "llm.interactive.context_limit_reached" }}
    hasFinalReply={false} />), /role="alert">本轮输入超过对话窗口的可用预算/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={{ ...turn, state: "failed", code: "llm.interactive.channel_context_limit_reached" }}
    hasFinalReply={false} />), /role="alert">本轮输入超过当前模型渠道的可用预算/u);
  const stopped = { ...turn, state: "failed" as const, code: "llm.interactive.step_limit_reached" };
  for (const recordKey of [undefined, "earlier-turn"]) {
    const html = renderToStaticMarkup(<InteractiveTurnActivity turn={stopped} hasFinalReply={false}
      {...(recordKey ? { recordKey } : {})} />);
    assert.match(html, /这一轮已达模型调用步数上限，未能完成。后续消息另起一轮。/u);
    assert.doesNotMatch(html, /等待模型|正在停止|class="spin"/u);
  }
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={{ ...turn, state: "failed", code: "llm.provider_context_length_unsupported" }}
    hasFinalReply={false} />), /role="alert">模型渠道拒绝了本轮输入/u);
  for (const [reason, text] of [
    ["tool_arguments_json", "工具参数 JSON 格式有误"],
    ["tool_arguments_truncated", "模型因长度限制未完成工具回复"],
    ["tool_arguments_too_large", "工具参数超过工作台单次大小限制"],
    ["tool_arguments_schema", "工具参数不符合工具要求"],
    ["multiple_calls", "模型一次返回了多个工具调用"],
    ["tool_loop", "模型校对后仍重复同一工具调用"],
    ["future_reason", "模型回复格式不符"],
  ]) {
    const failure: InteractiveTurn = { ...turn, state: "failed", code: `llm.interactive.response_invalid.${reason}` };
    assert.ok(renderToStaticMarkup(<InteractiveTurnActivity turn={failure} hasFinalReply={false} />).includes(`role="alert">${text}`));
  }
  const repair: InteractiveTurn = { ...turn, state: "waiting_model",
    code: "llm.interactive.reply_repairing.tool_arguments_truncated" };
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={repair} hasFinalReply={false} />), /长度限制未完成工具回复，正在改用较小步骤/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={repair} hasFinalReply={false} recordKey="history" />), /长度限制未完成工具回复，已请求模型缩小步骤/u);
  const oversized = { ...repair, code: "llm.interactive.reply_repairing.tool_arguments_too_large" };
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={oversized} hasFinalReply={false} />), /单次大小限制，模型正在缩小步骤/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={oversized} hasFinalReply={false} recordKey="history" />), /单次大小限制，已请求模型缩小步骤/u);
  const loop = { ...repair, code: "llm.interactive.reply_repairing.tool_loop" };
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={loop} hasFinalReply={false} />), /重复工具调用，模型正在校对/u);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={loop} hasFinalReply={false} recordKey="history" />), /重复工具调用，并请求模型校对/u);
});

test("a reopened 0.2.0 context failure is history, not active work or a limit on the next turn", () => {
  const context = checkedInteractiveContext({ ...ref, input_tokens: 22415, input_limit_tokens: 16896,
    soft_limit_tokens: 15206, media_tokens: 0, output_reserve_tokens: 2560, window_tokens: null,
    source: "compatibility_estimate", window_source: "unknown" });
  const turn: InteractiveTurn = { ...ref, state: "failed", code: "llm.interactive.context_limit_reached" };
  const history = mergeInteractiveEvents(emptyInteractiveTranscript(), {
    nextSequence: 3, hasMore: false, tailIncomplete: false, retryAfterMs: null, events: [
      { eventId: id(11), sequence: 1, kind: "turn.state", payload: { ...ref, state: "running", code: null } },
      { eventId: id(12), sequence: 2, kind: "context.state", payload: context },
      { eventId: id(13), sequence: 3, kind: "turn.state", payload: turn },
    ],
  });
  assert.equal(hasInteractiveWork(history), false);
  const restored = history.turns.get(interactiveTurnKey(ref));
  assert.ok(restored);
  assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={restored} hasFinalReply={false} context={history.context} />),
    /该轮按旧版保守预算停止。可以在此会话重新发送/u);
  assert.doesNotMatch(renderToStaticMarkup(<InteractiveTurnActivity turn={{ ...restored, turn_epoch: id(99) }}
    hasFinalReply={false} context={history.context} />), /保守预算/u);

  const newerTurn = { ...ref, turn_epoch: id(98) };
  const continued = mergeInteractiveEvents(history, { nextSequence: 5, hasMore: false, tailIncomplete: false, retryAfterMs: null, events: [
    { eventId: id(14), sequence: 4, kind: "turn.state", payload: { ...newerTurn, state: "waiting_model", code: null } },
    { eventId: id(15), sequence: 5, kind: "context.state", payload: { ...context, ...newerTurn } },
  ] });
  assert.deepEqual(continued.context, { ...context, ...newerTurn });
  const historical = renderToStaticMarkup(<InteractiveMessages rows={continued.rows} turns={continued.turns} />);
  assert.match(historical, /该轮按旧版保守预算停止。可以在此会话重新发送/u);
  assert.doesNotMatch(historical, /role="alert"/u);
});

test("terminal recheck failures explain the failed check without suggesting a resend", () => {
  const turn: InteractiveTurn = { ...ref, state: "failed", code: null };
  const render = (value: InteractiveTurn, recordKey?: string) =>
    renderToStaticMarkup(<InteractiveTurnActivity turn={value} hasFinalReply={false}
      {...(recordKey === undefined ? {} : { recordKey })} />);
  for (const [code, reason] of [
    ["llm.workbench.channels.unavailable", "工作台无法确认本轮模型渠道可用，回复已停止。"],
    ["llm.interactive.sequence_catalog_changed", "工作台无法确认本轮工具目录仍然有效，已停止本轮。"],
    ["llm.interactive.sequence_skill_unavailable", "工作台无法确认本轮技能仍可用，已停止本轮。"],
  ] as const) {
    const failed = { ...turn, code };
    const live = render(failed);
    assert.ok(live.includes(`role="alert">${reason}`));
    assert.ok(render(failed, "history").includes(`>${reason}<`));
    assert.doesNotMatch(live, /结果未确认|重试|重发|等待插话接续/u);
    const unknown = render({ ...failed, state: "unknown" });
    assert.match(unknown, /结果未确认/u);
    assert.ok(!unknown.includes(reason));
  }
});

test("private recheck sources survive history projection without changing the old failure codes", () => {
  const catalogCode = "llm.interactive.sequence_catalog_changed";
  const skillCode = "llm.interactive.sequence_skill_unavailable";
  function read(code: string, source: unknown, state = "failed"): InteractiveTurn {
    const [event] = checkedInteractiveEventPage({ next_sequence: 1, has_more: false, tail_incomplete: false, events: [
      { version: 1, sequence: 1, event_id: id(6), kind: "turn.state", payload: { ...ref, state, code, sequence_failure_source: source } },
    ] }, 0, 1).events;
    assert.equal(event?.kind, "turn.state");
    return event.payload;
  }
  for (const [source, code, reason] of [
    ["mcp", catalogCode, "MCP 工具目录"],
    ["browser", catalogCode, "浏览器工具"],
    ["engineering", catalogCode, "工程工具"],
    ["workbench_control", catalogCode, "控制工具未能通过复核"],
    ["skill_pin", skillCode, "选定的技能"],
    ["skill_offer", skillCode, "已披露的技能目录"],
  ] as const) {
    const turn = read(code, source);
    assert.equal(turn.code, code);
    assert.equal(turn.sequence_failure_source, source);
    const text = renderToStaticMarkup(<InteractiveTurnActivity turn={turn} hasFinalReply={false} />);
    assert.ok(text.includes(reason));
    assert.doesNotMatch(text, /重试|重发/u);
  }
  for (const source of ["private-detail-never-show-this", "skill_pin", "__proto__"]) {
    const turn = read(catalogCode, source);
    assert.equal(turn.sequence_failure_source, undefined);
    assert.match(renderToStaticMarkup(<InteractiveTurnActivity turn={turn} hasFinalReply={false} />),
      /工作台无法确认本轮工具目录仍然有效/u);
  }
  assert.equal(read(catalogCode, "mcp", "unknown").sequence_failure_source, undefined);
});

test("a failed attempt folds its work before continuation, while recovery and the original diagnosis stay visible", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { pretendToBeVisual: true });
  const document = dom.window.document as Document;
  const container = document.getElementById("root")!;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(container);
  const session: Session = { project_id: id(21), logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: id(22) }, target: { kind: "workbench" },
    title: "Issue history", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const failure = "工具参数不符合工具要求，未执行该调用";
  const following = { ...ref, turn_id: id(23) };
  const events: InteractiveEvent[] = [
    { eventId: id(31), sequence: 1, kind: "turn.state", payload: { ...ref, turn_epoch: id(30), state: "unknown", code: null } },
    { eventId: id(32), sequence: 2, kind: "message", payload: { ...user, text: "Original question", part_index: 0 } },
    { eventId: id(39), sequence: 3, kind: "message", payload: { ...user, role: "assistant", channel: "commentary",
      message_id: id(28), text: "First attempt progress", part_index: 0 } },
    { eventId: id(33), sequence: 4, kind: "turn.state", payload: {
      ...ref, state: "failed", code: "llm.interactive.response_invalid.tool_arguments_schema", continuable: true, working_ms: 3_000,
    } },
  ];
  const initialCount = events.length;
  const reads: number[] = [];
  let writes = 0;
  const unexpected = async () => assert.fail("Unexpected runtime call");
  const runtime: InteractiveConversationRuntime = {
    selectProjectDirectory: unexpected, listProjects: unexpected, listSessions: unexpected, mutateProject: unexpected,
    mutateSession: unexpected, resolveApproval: unexpected, readAgents: unexpected,
    modelOptions: async () => ({ default_model_option_ref: "fixture:model", settings_revision: 1, catalog_revision: 1,
      options: [{ model_option_ref: "fixture:model", display_name: "Fixture", operations: ["chat"], capabilities: [],
        health: "healthy", selectable: true, enabled: true }] }),
    readEvents: async (_scope, after) => {
      reads.push(after);
      return { events: events.slice(after), nextSequence: events.length, hasMore: false, tailIncomplete: false,
        retryAfterMs: null, canContinue: events.length === initialCount };
    },
    turn: async ({ action, request }) => {
      assert.ok(action === "start");
      assert.equal(request.question_ui, true, "the typed composer advertises clarification support even on continuation");
      writes += 1;
      const receipt = { ...following, action: "start", disposition: "accepted", request_id: request.request_id,
        request_sha256: "a".repeat(64), text: request.text, model_option_ref: "fixture:model", attachment_ids: [], continuation_of: ref } as const;
      events.push({ eventId: id(34), sequence: 5, kind: "turn.command", payload: receipt },
        { eventId: id(35), sequence: 6, kind: "message", payload: {
          ...user, ...following, message_id: id(24), text: request.text, part_index: 0,
        } },
        { eventId: id(36), sequence: 7, kind: "turn.state", payload: { ...following, state: "waiting_model", code: null } },
        { eventId: id(40), sequence: 8, kind: "message", payload: { ...user, ...following, role: "assistant", channel: "commentary",
          message_id: id(29), text: "Second attempt progress", part_index: 0 } });
      return receipt;
    },
  };
  const transcript = () => container.querySelector(".interactive-transcript")!;
  const liveActivity = () => container.querySelector(".interactive-session__messages > .interactive-turn-activity");
  const assertHistorical = () => {
    const items = Array.from(transcript().children);
    const issue = items.find((row) => row.textContent?.startsWith(failure));
    assert.ok(issue);
    assert.equal(issue.getAttribute("data-interactive-record"), `turn-issue/${interactiveTurnKey(ref)}`);
    assert.equal(issue.querySelector('[role="alert"]'), null);
    assert.deepEqual(items.filter((row) => row.tagName !== "DETAILS").map((row) => row.textContent),
      ["结果未确认", "我Original question", `${failure} · 等待插话接续`, "我Next question", "工作台Second attempt progress"]);
    assert.equal(liveActivity()?.textContent, "等待模型");
    assert.equal(container.querySelector('[role="alert"]'), null);
  };
  try {
    const state = createInteractiveSessionState();
    state.update((draft) => ({ ...draft, text: "Next question" }));
    await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={state} active />));
    assert.equal(liveActivity(), null);
    assert.equal(transcript().textContent?.split(failure).length, 2, "the failure is a single permanent record");
    assert.match(transcript().textContent ?? "", /结果未确认/u);
    assert.equal(transcript().querySelector<HTMLDetailsElement>("details")?.open, false);
    assert.match(transcript().querySelector("details")?.textContent ?? "", /First attempt progress/u);

    const send = container.querySelector<HTMLButtonElement>('button[aria-label="插话接续本轮"]');
    assert.ok(send && !send.disabled);
    await act(async () => send.click());
    assertHistorical();

    events.push({ eventId: id(37), sequence: 9, kind: "message", payload: {
      ...user, ...following, role: "assistant", item_id: id(25), message_id: id(25), text: "Confirmed final summary", part_index: 0,
    } }, { eventId: id(38), sequence: 10, kind: "turn.state", payload: {
      ...following, state: "completed", code: null, working_ms: 3_000, final_item_id: id(25),
    } });

    await act(async () => root.render(null));
    const readCount = reads.length;
    await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={createInteractiveSessionState()} active />));
    assert.equal(reads[readCount], 0);
    const disclosure = transcript().querySelector("details")!;
    assert.equal(transcript().querySelectorAll("details").length, 1);
    assert.equal(disclosure.open, false);
    assert.equal(disclosure.querySelector("summary")?.textContent, "用时 6 秒");
    assert.match(disclosure.textContent ?? "", /First attempt progress.*Second attempt progress/u);
    assert.doesNotMatch(disclosure.textContent ?? "", /Original question|Confirmed final summary|结果未确认|工具参数|Next question/u);
    assert.match(transcript().querySelector(`.interactive-turn-activity[title="llm.interactive.response_invalid.tool_arguments_schema"]`)?.textContent ?? "", /工具参数/u);
    assert.match(disclosure.nextElementSibling?.textContent ?? "", /Confirmed final summary/u);
    assert.equal(writes, 1);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  }
});

test("interleaved unrelated rows stay outside the completed round and paging keeps its boundary", () => {
  const following = { ...ref, turn_id: id(42) };
  const { message: final } = rows.at(-1)! as Extract<InteractiveTranscriptRow, { kind: "message" }>;
  const unrelated = { ...ref, turn_id: id(43) };
  const timeline: InteractiveTranscriptRow[] = [...rows.slice(0, -1), {
    kind: "message", key: "foreign", message: { ...user, ...unrelated, text: "Separate task", message_id: id(45) },
  }, { kind: "message", key: "final", message: { ...final, ...following } }];
  const turns = new Map<string, InteractiveTurn>([
    [interactiveTurnKey(ref), { ...ref, state: "failed", code: "llm.provider_response_failed", continuable: true, working_ms: 1_000 }],
    [interactiveTurnKey(following), { ...following, state: "completed", code: null, final_item_id: id(6), working_ms: 2_000 }],
  ]);
  const receipts = new Map([[id(44), { ...following, request_id: id(44), request_sha256: "a".repeat(64),
    action: "start", disposition: "accepted", text: "Continue", model_option_ref: "fixture:model", attachment_ids: [], continuation_of: ref } as const]]);
  const rounds = interactiveCompletedRounds(timeline, turns, receipts);
  assert.equal(rounds.length, 1);
  assert.deepEqual(interactiveRoundWindow({ start: 4, end: 5 }, rounds), { start: 0, end: timeline.length });
  const html = renderToStaticMarkup(<InteractiveMessages rows={timeline} rounds={rounds} />);
  assert.match(html, /Start the task.*Separate task.*<details.*用时 3 秒.*<\/details>.*Final answer/u);
});

test("bounded native history folds a long chain and permits scrolling through newly arrived records", { timeout: 5_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { pretendToBeVisual: true });
  const document = dom.window.document as Document;
  const container = document.getElementById("root")!;
  const activeResizes = new Set<() => void>();
  class TranscriptResize {
    constructor(private readonly sync: () => void) {}
    observe(element: Element) {
      if (element.classList.contains("interactive-transcript")) activeResizes.add(this.sync);
    }
    disconnect() { activeResizes.delete(this.sync); }
  }
  const globals = { window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true, ResizeObserver: TranscriptResize };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(container);
  const state = createInteractiveSessionState();
  const scope = { project_id: id(1001), conversation_id: id(1002) };
  const session: Session = { project_id: scope.project_id, logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: scope.conversation_id }, target: { kind: "workbench" },
    title: "Long private history", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const attempt = { ...ref, turn_id: id(1003) };
  const recovery = { ...ref, turn_id: id(1004) };
  const terminal = { ...recovery, state: "completed", code: null, final_item_id: id(1005), working_ms: 1_000 } as const;
  const wire: { version: number; sequence: number; event_id: string; kind: string; payload: object }[] = [];
  const append = (kind: string, payload: object) => wire.push({ version: 1, sequence: wire.length + 1, event_id: id(3000 + wire.length), kind, payload });
  const message = (turn: typeof ref, item: number, text: string, channel?: "commentary" | "partial_answer" | "final_answer") =>
    append("message", { ...turn, item_id: id(item), message_id: id(item), role: channel === undefined ? "user" : "assistant",
      ...(channel === undefined ? {} : { channel }), part_index: 0, complete: true, text });
  const continuation = (turn: typeof ref, before: typeof ref, item: number, text: string) => {
    append("turn.command", { ...turn, action: "start", disposition: "accepted", request_id: id(item), request_sha256: "a".repeat(64),
      text, model_option_ref: "fixture:model", continuation_of: before });
    message(turn, item, text);
  };
  message(ref, 1006, "Original material");
  message(ref, 1007, "Initial progress", "commentary");
  append("turn.state", { ...ref, state: "failed", code: "llm.provider_response_failed", continuable: true, working_ms: 1_000 });
  continuation(attempt, ref, 1008, "Try the next approach");
  for (let index = 0; index < 36; index++) {
    const item = 1100 + index * 3;
    message(attempt, item, `Progress ${index}`, "commentary");
    const tool = { ...attempt, effect_id: id(item + 1), descriptor_ref: `fixture.read.${index}` };
    append("tool.state", { ...tool, state: "running" });
    append("tool.state", { ...tool, state: "completed" });
    message(attempt, item + 2, `Draft ${index}`, "partial_answer");
    if (index === 29) {
      append("turn.command", { ...attempt, action: "steer", disposition: "queued", request_id: id(1009),
        request_sha256: "b".repeat(64), text: "Keep source numbering" });
      message(attempt, 1009, "Keep source numbering");
    }
  }
  append("turn.state", { ...attempt, state: "failed", code: "llm.interactive.response_invalid.tool_arguments_schema", continuable: true, working_ms: 3_000 });
  continuation(recovery, attempt, 1010, "Finish the remaining review");
  message(recovery, 1011, "Final recovery progress", "commentary");
  message(recovery, 1005, "Confirmed delivery", "final_answer");
  append("turn.state", terminal);

  const before: number[] = [];
  let signalCurrent: () => void = () => undefined;
  const current = new Promise<void>((resolve) => { signalCurrent = resolve; });
  const runtime: InteractiveConversationRuntime = {
    ...interactiveConversationRuntime,
    modelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 1, catalog_revision: 1 }),
    readEvents: async () => assert.fail("native history must not switch to a full read"),
    turn: async () => assert.fail("reading must not resubmit work"),
    readHistory: async (_scope, epoch, request) => {
      assert.equal(epoch, session.owner_epoch);
      assert.equal(request.limit, 50);
      const end = request.mode === "before" ? request.sequence - 1 : wire.length;
      const start = request.mode === "follow" ? request.sequence : Math.max(0, end - request.limit);
      if (request.mode === "before") before.push(start);
      if (request.mode === "current") signalCurrent();
      const page = checkedInteractiveEventPage({ events: wire.slice(start, end), next_sequence: end, has_more: false, tail_incomplete: false }, start, request.limit);
      return { startSequence: start, page, ...(request.mode === "current" || request.mode === "follow" ? {
        state: { activeTurns: [], approvals: [], terminal, compacting: false, receipts: new Map() },
      } : {}) };
    },
  };
  const transcript = () => container.querySelector(".interactive-transcript")!;
  const button = (label: string) => [...container.querySelectorAll<HTMLButtonElement>("button")].find((item) => item.textContent === label);
  const assertFolded = () => {
    const details = transcript().querySelectorAll<HTMLDetailsElement>("details.interactive-activity-group--round");
    assert.equal(details.length, 1, "visible work stays collapsed as one logical round");
    assert.equal(details[0]?.open, false);
    assert.ok(transcript().querySelectorAll("[data-interactive-record]").length <= 96);
    assert.ok(transcript().querySelectorAll(".interactive-tool-row").length > 0);
    assert.ok([...transcript().querySelectorAll(".interactive-tool-row, article[data-channel='commentary']")]
      .every((row) => row.closest("details") === details[0]));
    assert.ok([...transcript().querySelectorAll("article[data-self='true'], article[data-channel='final_answer'], .interactive-turn-activity")]
      .every((row) => row.closest("details") === null));
  };
  try {
    await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={state} active />));
    await act(async () => current);
    assertFolded();
    assert.match(transcript().textContent ?? "", /Keep source numbering.*工具参数不符合工具要求.*Confirmed delivery/u);
    assert.doesNotMatch(transcript().textContent ?? "", /Original material|fixture\.read\.0已完成/u);
    for (let index = 0; index < 6 && button("查看更早消息") !== undefined; index++) {
      await act(async () => button("查看更早消息")?.click());
      assertFolded();
    }
    assert.equal(button("查看更早消息"), undefined);
    assert.deepEqual(before, [wire.length - 100, wire.length - 150, 0]);
    assert.match(transcript().textContent ?? "", /Original material.*Initial progress/u);
    assert.doesNotMatch(transcript().textContent ?? "", /Confirmed delivery/u);
    assert.ok(button("回到最新")?.closest(".interactive-session__footer"), "tail navigation remains outside the scrolled page");
    assert.ok(button("较新消息")?.closest(".interactive-session__footer"));
    await act(async () => button("回到最新")?.click());
    assert.equal(button("回到最新"), undefined);
    assertFolded();
    assert.equal(transcript().textContent?.match(/Confirmed delivery/gu)?.length, 1);
    const surface = container.querySelector<HTMLDivElement>(".interactive-session__messages")!;
    let height = 1200;
    let addedHeight = () => 0;
    let position = 0;
    Object.defineProperties(surface, {
      scrollHeight: { get: () => height + addedHeight() }, clientHeight: { value: 400 },
      // jsdom has no layout, so emulate the browser's clamped scrollTop.
      scrollTop: { get: () => position, set: (y: number) => { position = Math.min(surface.scrollHeight - 400, Math.max(0, y)); } },
    });
    const scroll = async (top: number) => {
      surface.scrollTop = top;
      await act(async () => { surface.dispatchEvent(new dom.window.Event("scroll")); });
    };
    await scroll(500);
    assert.equal(button("回到最新"), undefined, "content growth during a tail jump is not an upward scroll");
    await scroll(300);
    assert.ok(button("回到最新"), "reading above the tail pins the window");
    await scroll(800);
    assert.equal(button("回到最新"), undefined, "scrolling back to the actual tail resumes following");
    assert.equal(activeResizes.size, 1);
    // Delivery cards resolve after the terminal text, without another event page.
    for (const resize of activeResizes) resize();
    assert.equal(surface.scrollTop, 800, "no jump when already aligned");
    await scroll(700);
    assert.equal(activeResizes.size, 0, "older pages never follow a late delivery");
    assert.equal(surface.scrollTop, 700);
    await scroll(800);
    assert.equal(activeResizes.size, 1);
    height += 108;
    for (const resize of activeResizes) resize();
    assert.equal(surface.scrollTop, height - surface.clientHeight, "the full delivery is visible, not just its leading edge");

    const nextTurn = { ...ref, turn_id: id(1250) };
    const refreshTail = () => act(async () => {
      state.update((draft) => ({ ...draft, queueReceiptRevision: draft.queueReceiptRevision + 1 }));
    });
    message(nextTurn, 1251, "Current reading anchor");
    append("turn.state", { ...nextTurn, state: "waiting_model", code: null });
    await refreshTail();
    const retained = [...transcript().querySelectorAll("article")].find((row) => row.textContent?.includes("Current reading anchor"));
    assert.ok(retained);
    const oldBottom = height - surface.clientHeight;
    const hasSteer = () => transcript().textContent?.includes("Newly admitted steering") ?? false;
    Object.defineProperty(surface, "getBoundingClientRect", { value: () => new dom.window.DOMRect(0, 0, 300, 400) });
    Object.defineProperty(retained, "getBoundingClientRect", {
      value: () => new dom.window.DOMRect(0, oldBottom + 56 - position - (hasSteer() ? 36 : 0), 300, 400),
    });
    addedHeight = () => hasSteer() ? 180 : 0;
    await scroll(oldBottom - 100);
    append("turn.command", { ...nextTurn, action: "steer", disposition: "queued", request_id: id(1252),
      request_sha256: "c".repeat(64), text: "Newly admitted steering" });
    message(nextTurn, 1252, "Newly admitted steering");
    message(nextTurn, 1253, "Answer after steering", "commentary");
    await refreshTail();
    assert.equal(surface.scrollTop, oldBottom - 100, "new events do not move a reader still above the old end");
    assert.ok(button("较新消息"));
    assert.equal(hasSteer(), false, "the old page is still pinned");
    await scroll(oldBottom);
    assert.match(transcript().textContent ?? "", /Newly admitted steering.*Answer after steering/u);
    assert.equal(surface.scrollTop, oldBottom - 36, "advancing retains the visible row at the same offset");
    assert.ok(button("回到最新"), "the expanded page is not at its actual bottom yet");
    await scroll(surface.scrollHeight);
    assert.equal(button("回到最新"), undefined, "ordinary scrolling through the new content restores tail following");

    await scroll(surface.scrollHeight - surface.clientHeight - 136);
    message(nextTurn, 1254, "More progress after steering", "commentary");
    await refreshTail();
    assert.doesNotMatch(transcript().textContent ?? "", /More progress after steering/u);
    // If a pinned page is already flush with the viewport bottom, wheel input produces no DOM scroll event.
    surface.scrollTop = surface.scrollHeight;
    const wheel = (target: Element, deltaY: number) => act(async () => {
      target.dispatchEvent(new dom.window.WheelEvent("wheel", { bubbles: true, deltaY }));
    });
    await wheel(surface, -60);
    const inner = document.createElement("pre");
    inner.style.overflowY = "auto";
    Object.defineProperties(inner, { scrollHeight: { value: 200 }, clientHeight: { value: 80 } });
    surface.append(inner);
    await wheel(inner, 60);
    inner.remove();
    assert.doesNotMatch(transcript().textContent ?? "", /More progress after steering/u, "upward and nested wheel input leave the page alone");
    await wheel(surface, 60);
    assert.match(transcript().textContent ?? "", /More progress after steering/u, "a downward wheel tick continues past the old bottom");
    await wheel(surface, 60);
    assert.equal(button("回到最新"), undefined, "wheel alone can return to the live tail");
    assert.equal(before.length, 3, "returning to the local tail does not reread older records");
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  }
});

test("terminal work never hides actionable rows, diagnostics, or attachment anchors", () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const approval: InteractiveApproval = { approval_id: id(2001), action_sha256: "a".repeat(64), permission_revision: "b".repeat(64),
    action: "tool", ref: "fixture.read", mode: "user_approval", expires_at_unix_ms: 1_900_000_000_000, turn: ref, preview: {} };
  for (const state of ["failed", "interrupted", "unknown"] as const) {
    const turn = { ...ref, state, code: null };
    const timeline: InteractiveTranscriptRow[] = [...rows.slice(0, -1),
      { kind: "approval", key: "pending", approval },
      { kind: "approval", key: "settled", approval: { ...approval, approval_id: id(2002) }, settlement: "approved" },
      { kind: "message", key: "attached", message: { ...user, role: "assistant", channel: "commentary", text: "File evidence", attachmentIds: [id(2003)] } },
      { kind: "steer", key: "unsent", status: "not_included", receipt: { ...ref, action: "steer", disposition: "queued",
        request_id: id(2004), request_sha256: "c".repeat(64), text: "Keep unsent draft" } },
      { kind: "turn_issue", key: "diagnosis", turn },
    ];
    const turns = new Map([[interactiveTurnKey(ref), turn]]);
    const dom = new JSDOM(renderToStaticMarkup(<InteractiveMessages rows={timeline} turns={turns} rounds={interactiveCompletedRounds(timeline, turns)}
      originalDeliveryKeys={new Set(["read"])} renderOriginals={(key) => key === "read" ? <output data-file="">Verified file</output> : null}
      renderApproval={(row) => <section data-approval={row.key} />} onRetrieveSteer={() => {}} />));
    const document = dom.window.document as Document;
    const roundDisclosure = "details.interactive-activity-group--round";
    const details = document.querySelector<HTMLDetailsElement>(roundDisclosure);
    assert.equal(details?.open, state === "unknown" ? undefined : false);
    for (const selector of ["[data-approval='pending']", "[data-interactive-record='diagnosis']", "[data-interactive-record='cmd']",
      "[data-interactive-record='unsent']", "ul[aria-label='消息附件']", "[data-file]"]) {
      const item = document.querySelector(selector);
      assert.ok(item, selector);
      assert.equal(item.closest(roundDisclosure), null, selector);
    }
    assert.equal(document.querySelector("[data-approval='settled']")?.closest(roundDisclosure), details);
    assert.equal(document.querySelector("[data-interactive-record='progress']")?.closest(roundDisclosure), details);
    assert.match(document.body.textContent ?? "", /Keep unsent draft.*取回到草稿/u);
    assert.equal(document.querySelector("article[data-channel='final_answer']"), null);
    dom.window.close();
  }
});

test("anchoring when work closes restores the scroll position without reopening its disclosure", () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM(`<div id="surface"><article data-interactive-record="change">Progress</article></div>`);
  const surface = dom.window.document.getElementById("surface") as HTMLDivElement;
  const bounds = (top: number, height: number) => () => new dom.window.DOMRect(0, top, 450, height);
  surface.getBoundingClientRect = bounds(10, 150);
  surface.querySelector("article")!.getBoundingClientRect = bounds(40, 20);
  const anchor = interactiveReadingAnchor(surface);
  assert.deepEqual(anchor, { key: "change", top: 30 });
  surface.innerHTML = `<details class="interactive-activity-group--round"><summary data-interactive-anchor="other">Work</summary>
    <article data-interactive-record="change">Progress</article></details>`;
  surface.querySelector("summary")!.getBoundingClientRect = bounds(50, 20);
  surface.querySelector("article")!.getBoundingClientRect = bounds(75, 20);
  restoreInteractiveReadingAnchor(surface, anchor!);
  assert.equal(surface.querySelector("details")?.open, false);
  assert.equal(surface.scrollTop, 10);
  assert.deepEqual(interactiveReadingAnchor(surface), { key: "other", top: 40, summary: true });
  dom.window.close();
});

for (const outcome of ["stopped", "unknown", "approved"] as const) test(outcome === "stopped"
  ? "a late stopped approval closes immediately and leaves queue control to the owner"
  : outcome === "unknown" ? "refusal from operation details sends only its reason and reads the unconfirmed receipt without replay"
    : "approval with instructions sends only those instructions and is still approved", { timeout: 5_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const document = dom.window.document as Document;
  const container = document.getElementById("root")!;
  const globals = { window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(container);
  const scope = { project_id: id(61), conversation_id: id(62) };
  const session: Session = { project_id: scope.project_id, logical_project: false, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: scope.conversation_id }, target: { kind: "workbench" },
    title: "Approval race", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { send: true, rename: true, close: true } };
  const identity = { approval_id: id(63), action_sha256: "a".repeat(64), permission_revision: "b".repeat(64) };
  const queue = { revision: 5, paused: true, entries: [{ turn_id: id(64), turn_epoch: id(65), entry_id: id(66),
    text: "Queued follow-up", model_option_ref: null, attachment_ids: [] }] };
  const waiting: InteractiveTurn = { ...ref, state: "waiting_approval", code: null };
  const terminal: InteractiveTurn = { ...ref, state: "interrupted", code: null };
  const approval: InteractiveApproval = { ...identity, turn: ref, ref: "fixture.read", action: "tool", mode: "user_approval",
    expires_at_unix_ms: Date.now() + 30 * 60_000, preview: { operation: "read_text", target: "C:\\private\\notes.txt" } };
  const events: InteractiveEvent[] = [
    { eventId: id(67), sequence: 1, kind: "turn.state", payload: waiting },
    { eventId: id(68), sequence: 2, kind: "approval.requested", payload: approval },
  ];
  const decisions: InteractiveApprovalDecision[] = [];
  let writes = 0;
  let currentRead: (() => void) | undefined;
  const firstCurrentRead = new Promise<void>((resolve) => { currentRead = resolve; });
  let terminalRead: (() => void) | undefined;
  const unexpectedWrite = async () => { writes++; return assert.fail("Unexpected send or queue mutation"); };
  const runtime: InteractiveConversationRuntime = { ...interactiveConversationRuntime,
    modelOptions: async () => ({ default_model_option_ref: null, settings_revision: 1, catalog_revision: 1, options: [] }),
    readEvents: async () => assert.fail("Native history must not fall back to the full event reader"),
    readHistory: async (incoming, ownerEpoch, request) => {
      assert.deepEqual(incoming, scope);
      assert.equal(ownerEpoch, session.owner_epoch);
      const after = request.mode === "follow" ? request.sequence : 0;
      const settled = events.length > 2;
      if (request.mode === "current") currentRead?.();
      if (after === 2 && settled) terminalRead?.();
      return { startSequence: after,
        page: { events: events.slice(after), nextSequence: events.length, hasMore: false, tailIncomplete: false, retryAfterMs: null, queue },
        ...(request.mode === "preview" ? {} : { state: { activeTurns: settled ? [] : [waiting], approvals: settled ? [] : [approval],
          ...(settled ? { terminal } : {}), compacting: false, receipts: new Map() } }) };
    },
    resolveApproval: async (decision) => {
      decisions.push(decision);
      if (outcome === "approved") return { ...identity, status: "approved" };
      throw new DesktopRuntimeError(outcome === "stopped"
        ? "conversation.framework.approval_stopped" : "conversation.framework.approval_result_unknown", "");
    },
    turn: unexpectedWrite,
    queue: { read: async () => queue, readReceipt: async () => null, mutate: unexpectedWrite },
  };
  const button = (label: string, region: Element = container) => [...region.querySelectorAll<HTMLButtonElement>("button")]
    .find((candidate) => candidate.textContent?.trim() === label);
  try {
    const state = createInteractiveSessionState();
    await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={state} active />));
    await act(async () => await firstCurrentRead);
    const card = container.querySelector('[aria-label="操作审批"]');
    assert.ok(card);
    const details = card.querySelector("details");
    assert.ok(details && !details.open);
    const deny = outcome === "unknown";
    const control = button(deny ? "拒绝" : "批准", card);
    assert.ok(control && !control.disabled);
    const feedback = card.querySelector<HTMLInputElement>('input[aria-label="拒绝理由（可选）"]');
    const instructions = card.querySelector<HTMLInputElement>('input[aria-label="执行指示（可选）"]');
    assert.ok(feedback && instructions);
    await act(async () => {
      if (deny) details.open = true;
      const value = Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")?.set;
      value?.call(feedback, "  For denial only  ");
      feedback.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
      value?.call(instructions, outcome === "stopped" ? "   " : "  Keep originals  ");
      instructions.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    if (deny) assert.match(details.textContent ?? "", /notes\.txt/u);
    await act(async () => control.click());
    assert.deepEqual(decisions, [{ ...scope, ...identity,
      ...(deny ? { decision: "deny", denial_feedback: "For denial only" }
        : outcome === "approved" ? { decision: "approve", approval_feedback: "Keep originals" } : { decision: "approve" }) }]);
    const approvalStatus = "已批准并附执行指示";
    assert.equal(card.querySelector('[role="status"]')?.textContent, deny ? "决定未确认" : outcome === "approved" ? approvalStatus : "轮次已停止");
    if (deny) {
      assert.equal(details.open, true, "the original details stay open while the decision is unconfirmed");
      assert.equal(button("批准", card)?.disabled, true);
      assert.equal(button("拒绝", card)?.disabled, true);
      await act(async () => control.click());
    } else assert.equal(button("批准", card), undefined);
    assert.equal(state.read().error, null);
    assert.equal(state.read().queueMutation, null);
    assert.equal(button("继续队列")?.disabled, true, "approval refusal is not an authoritative turn or queue transition");

    await act(async () => {
      const read = new Promise<void>((resolve) => { terminalRead = resolve; });
      events.push({ eventId: id(69), sequence: 3, kind: "approval.resolved", payload: { ...identity,
        ...(outcome === "approved" ? { status: "approved", feedback_pending: true } : { status: deny ? "denied" : "stopped" }) } },
        { eventId: id(70), sequence: 4, kind: "turn.state", payload: terminal });
      await read;
    });
    assert.equal(button("继续队列")?.disabled, false);
    assert.match(container.querySelector('[aria-label="队列操作"]')?.textContent ?? "", /已暂停.*Queued follow-up/u);
    const archived = container.querySelector('[aria-label="操作审批"]');
    assert.equal(archived?.closest<HTMLDetailsElement>("details.interactive-activity-group--round")?.open, false);
    assert.equal(archived?.querySelector('[role="status"]')?.textContent, deny ? "已拒绝" : outcome === "approved" ? "已批准并附指示，未执行" : "轮次已停止");
    assert.equal(decisions.length, 1, "reading the original settlement must not resend the decision");
    assert.equal(writes, 0);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  }
});

for (const picked of ["b", "custom"] as const) test(`a clarification answer (${picked}) uses the exact question and preserves the conversation draft`,
  { timeout: 5_000 }, async () => {
    const { JSDOM } = createRequire(import.meta.url)("jsdom");
    const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
    const document = dom.window.document as Document;
    const container = document.getElementById("root")!;
    const globals = { window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true };
    const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
    for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
    const { createRoot } = await import("react-dom/client");
    const root = createRoot(container);
    const scope = { project_id: id(801), conversation_id: id(802) };
    const session: Session = { project_id: scope.project_id, logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
      session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: scope.conversation_id },
      target: { kind: "workbench" }, title: "Clarification", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
      capabilities: { send: true, rename: true, close: true } };
    const source = { turn_id: id(803), turn_epoch: id(804) };
    const questionId = id(805);
    const answered = { turn_id: id(806), turn_epoch: id(807), state: "completed", code: null } as const;
    const terminal: InteractiveTurn = { ...source, state: "completed", final_item_id: questionId, code: null,
      workbench_question: { question_id: questionId, prompt: "Which format should I use?",
        options: [{ option_id: "a", label: "Overview" }, { option_id: "b", label: "Detailed" }] } };
    // One case starts with the question outside the recent event page.
    const firstCursor = picked === "b" ? 1 : 0;
    const events: InteractiveEvent[] = picked === "b" ? [] : [{ eventId: id(811), sequence: 1, kind: "message",
      payload: { ...source, item_id: questionId, message_id: questionId, role: "assistant", channel: "final_answer",
        text: terminal.workbench_question!.prompt, part_index: 0, complete: true, attachmentIds: [] } }];
    events.push({ eventId: id(808), sequence: events.length + 1, kind: "turn.state", payload: terminal });
    const initialCount = events.length;
    const commands: InteractiveTurnCommand[] = [];
    let recorded: InteractiveTurnReceipt | undefined;
    let loaded: (() => void) | undefined;
    const firstCurrent = new Promise<void>((resolve) => { loaded = resolve; });
    const queue = { revision: 1, paused: false, entries: [] };
    const publishReceipt = () => {
      assert.ok(recorded);
      events.push({ eventId: id(809), sequence: initialCount + 1, kind: "turn.command", payload: recorded },
        { eventId: id(810), sequence: initialCount + 2, kind: "turn.state", payload: answered });
    };
    const runtime: InteractiveConversationRuntime = {
      ...interactiveConversationRuntime,
      modelOptions: async () => ({ default_model_option_ref: "fixture:model", settings_revision: 1, catalog_revision: 1,
        options: [{ model_option_ref: "fixture:model", display_name: "Fixture", operations: ["chat"], capabilities: [],
          health: "healthy", selectable: true, enabled: true }] }),
      resolveApproval: async () => assert.fail("A clarification cannot approve an operation"),
      readEvents: async () => assert.fail("Stay on the private native history port"),
      readHistory: async (incoming, ownerEpoch, request) => {
        assert.deepEqual(incoming, scope);
        assert.equal(ownerEpoch, session.owner_epoch);
        const after = request.mode === "follow" ? request.sequence : firstCursor;
        if (request.mode === "current") loaded?.();
        const receipt = events.length === initialCount ? null : recorded ?? null;
        return { startSequence: after,
          page: { events: events.slice(after), nextSequence: events.length, hasMore: false, tailIncomplete: false, retryAfterMs: null, queue },
          ...(request.mode !== "follow" && request.mode !== "current" ? {} :
            { state: { activeTurns: [], approvals: [], terminal: receipt === null ? terminal : answered, compacting: false,
              receipts: new Map(request.receiptIds.map((id) => [id, { receipt, missing: receipt === null }])) } }) };
      },
      turn: async (command) => {
        commands.push(command);
        assert.equal(command.action, "start");
        const { request } = command;
        assert.equal(request.model_option_ref, picked === "b" ? null : "fixture:model");
        assert.equal(request.attachment_ids, undefined);
        assert.deepEqual(request.question_reply, { ...source, question_id: questionId, ...(picked === "b" ? { option_id: "b" } : {}) });
        assert.equal(request.text, picked === "b" ? "" : "Reply in my words");
        recorded = { ...answered, action: "start", disposition: "accepted", request_id: request.request_id,
          request_sha256: "a".repeat(64), text: picked === "b" ? "Detailed" : request.text, model_option_ref: "fixture:model",
          attachment_ids: [], ...(request.question_reply === undefined ? {} : { question_reply: request.question_reply }) };
        if (picked === "b") throw new DesktopRuntimeError("llm.interactive.response_unconfirmed", "");
        publishReceipt();
        return recorded;
      },
    };
    const state = createInteractiveSessionState();
    state.update((draft) => ({ ...draft, text: "Unsent conversation draft",
      ...(picked === "custom" ? { choice: { kind: "workbench" as const, modelRef: "fixture:model" } } : {}) }));
    const card = () => container.querySelector<HTMLElement>(".interactive-question");
    const send = () => card()?.querySelector<HTMLButtonElement>('button[type="submit"]');
    try {
      await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={state} active />));
      await act(async () => firstCurrent);
      assert.equal(container.textContent?.match(/Which format should I use\?/gu)?.length, 1,
        "the current card restores its prompt if the final message is outside the suffix, without doubling it otherwise");
      assert.equal(send()?.disabled, true, "choices are explicit and are not themselves a send action");
      const reveals: (boolean | ScrollIntoViewOptions | undefined)[] = [];
      send()!.scrollIntoView = options => { reveals.push(options); };
      await act(async () => card()?.querySelector<HTMLInputElement>(`input[value="${picked}"]`)?.click());
      if (picked === "custom") {
        assert.equal(send()?.disabled, true);
        const input = card()?.querySelector("textarea");
        assert.ok(input);
        await act(async () => {
          Object.getOwnPropertyDescriptor(dom.window.HTMLTextAreaElement.prototype, "value")?.set?.call(input, "  Reply in my words  ");
          input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
        });
      }
      assert.equal(send()?.disabled, false);
      assert.deepEqual(reveals, picked === "custom" ? [{ block: "nearest", inline: "nearest" }] : []);
      await act(async () => send()?.click());
      if (picked === "b") {
        assert.equal(send()?.disabled, true);
        await act(async () => send()?.click());
        assert.equal(state.read().pending?.state, "unknown");
        publishReceipt();
        const check = [...container.querySelectorAll("button")].find((button) => button.textContent?.trim() === "核对发送状态");
        assert.ok(check && !check.disabled);
        await act(async () => check.click());
      } else assert.match(card()?.textContent ?? "", /已回答/u);
      assert.equal(commands.length, 1, "the original answer is never replayed when reading the receipt");
      assert.equal(state.read().pending, null);
      assert.equal(state.read().text, "Unsent conversation draft");
      assert.ok(!send());
    } finally {
      await act(async () => root.unmount());
      dom.window.close();
      for (const [name, descriptor] of previous) {
        if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
        else Object.defineProperty(globalThis, name, descriptor);
      }
    }
  });

test("a Workbench session reads Beichen's recorded clarification and never submits it again", { timeout: 5_000 }, async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const container = dom.window.document.getElementById("root")!;
  const globals = { window: dom.window, document: dom.window.document, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(container);
  const scope = { project_id: id(821), conversation_id: id(822) };
  const session: Session = { project_id: scope.project_id, logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
    session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: scope.conversation_id },
    target: { kind: "workbench" }, title: "Clarification provenance", state: "open", revision: 1, created_at_unix_ms: 1,
    updated_at_unix_ms: 1, capabilities: { send: true, rename: true, close: true } };
  const questionId = id(823);
  const answerTurn = { turn_id: id(824), turn_epoch: ref.turn_epoch };
  const answerId = id(825);
  const question = { question_id: questionId, prompt: "Which format should I use?",
    options: [{ option_id: "a", label: "Overview" }, { option_id: "b", label: "Detailed" }] };
  let sequence = 0;
  const wire = (kind: string, payload: unknown) => ({ version: 1, sequence: ++sequence, event_id: id(830 + sequence), kind, payload });
  const events = [
    wire("turn.state", { ...ref, state: "completed", final_item_id: questionId, workbench_question: question }),
    wire("turn.command", { ...answerTurn, action: "start", disposition: "accepted", request_id: answerId, request_sha256: "a".repeat(64),
      model_option_ref: "fixture:model", text: "Detailed", question_reply: { ...ref, question_id: questionId, option_id: "b" }, answer_source: "beichen" }),
    wire("item.started", { ...answerTurn, item_id: answerId, item_type: "user_message" }),
    wire("item.completed", { ...answerTurn, item_id: answerId, item_type: "user_message", text: "Detailed", part_index: 0, complete: true }),
    wire("turn.state", { ...answerTurn, state: "completed" }),
  ];
  let confirmRead: (() => void) | undefined;
  const currentRead = new Promise<void>((resolve) => { confirmRead = resolve; });
  const unexpected: string[] = [];
  const runtime: InteractiveConversationRuntime = {
    ...createInteractiveConversationRuntime(async (_native, protocol, request) => {
      if (protocol !== "conversation.framework.session.history.read") {
        unexpected.push(protocol);
        throw new Error(protocol);
      }
      const input = request as Record<string, unknown>;
      if (input.mode === "current") confirmRead?.();
      return fixtureHistoryPage(input, events);
    }, { nativeHistory: true }),
    modelOptions: async () => ({ default_model_option_ref: null, settings_revision: 1, catalog_revision: 1, options: [] }),
  };
  try {
    const state = createInteractiveSessionState();
    await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={state} active />));
    await act(async () => await currentRead);
    const card = container.querySelector(".interactive-question");
    assert.equal(card?.querySelector("small")?.textContent, "北辰代答");
    assert.equal(card?.querySelector("form"), null);
    const reply = container.querySelector(`article[data-interactive-record="message/${interactiveTurnKey(answerTurn)}/${answerId}"]`);
    assert.equal(reply?.querySelector(".interactive-message__author strong")?.textContent, "北辰代答");
    assert.equal(reply?.getAttribute("data-self"), "false");
    assert.match(reply?.textContent ?? "", /Detailed/u);
    assert.deepEqual(unexpected, [], "reading actor provenance must not send or resolve anything");
    assert.equal(state.read().pending, null);
  } finally {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  }
});

test("partial answers stay in the work record while multipart delivery has one action toolbar", () => {
  const { message: final } = rows.at(-1)! as Extract<InteractiveTranscriptRow, { kind: "message" }>;
  const partial = { kind: "message", key: "partial", message: { ...final, item_id: id(53),
    channel: "partial_answer", text: "Stable earlier fragment" } } as const;
  const firstFinal = { kind: "message", key: "summary-one", message: { ...final, item_id: id(54), text: "First confirmed section",
    attachmentIds: [id(55)] } } as const;
  const activeRows = [rows[0]!, partial];
  const falseFinal = new Map([[interactiveTurnKey(ref), { ...ref, state: "completed", code: null, final_item_id: id(53) } as const]]);
  assert.deepEqual(interactiveCompletedRounds(activeRows, falseFinal), []);
  const all = [...activeRows, firstFinal, rows.at(-1)!];
  const turns = new Map([[interactiveTurnKey(ref), { ...ref, state: "completed", code: null, working_ms: 2_000,
    final_item_ids: [id(54), id(6)], final_item_id: id(6) } as const]]);
  const html = renderToStaticMarkup(<InteractiveMessages rows={all} turns={turns} rounds={interactiveCompletedRounds(all, turns)}
    finalActions={(row, text) => <span data-boundary={row.message.item_id}>{text.replace(/\n+/gu, " / ")}</span>} />);
  assert.match(html, /<details.*阶段性答复.*Stable earlier fragment.*<\/details>.*First confirmed section.*Final answer.*data-boundary=.*First confirmed section \/ Final answer/u);
  assert.match(html, /<\/details>.*First confirmed section.*aria-label="消息附件".*Final answer/u);
  assert.equal(html.match(/data-boundary/gu)?.length, 1);
  const tail = renderToStaticMarkup(<InteractiveMessages rows={all.slice(-1)} rowOffset={all.length - 1} turns={turns}
    rounds={interactiveCompletedRounds(all, turns)} finalActions={() => assert.fail("The whole summary is not in this page")} />);
  assert.match(tail, /Final answer/u);
  assert.doesNotMatch(tail, /First confirmed section|阶段性答复/u);
});
