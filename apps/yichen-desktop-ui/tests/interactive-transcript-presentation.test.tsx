import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { interactiveConversationRuntime, type InteractiveAgent, type InteractiveApprovalDecision, type InteractiveConversationRuntime,
  type InteractiveEvent, type InteractiveSession as Session, type InteractiveTurn } from "../src/platform/interactive-conversation-runtime.js";
import { InteractiveMessages, InteractiveTurnActivity } from "../src/modules/conversation/interactive-messages.js";
import { InteractiveSession } from "../src/modules/conversation/interactive-session.js";
import { interactiveCompletedRounds, interactiveRoundWindow } from "../src/modules/conversation/interactive-rounds.js";
import { createInteractiveSessionState } from "../src/modules/conversation/interactive-session-state.js";
import { emptyInteractiveTranscript, hasInteractiveWork, interactiveTurnKey, mergeInteractiveEvents, type InteractiveTranscriptRow } from "../src/modules/conversation/interactive-transcript.js";
import { checkedInteractiveContext } from "../src/platform/interactive-context.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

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
  assert.doesNotMatch(render("completed"), /<details/u, "without an authoritative final, do not collapse earlier work");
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

test("recoverable errors stay with the interjection and collapse only after successful delivery and reopening", async () => {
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
    { eventId: id(33), sequence: 3, kind: "turn.state", payload: {
      ...ref, state: "failed", code: "llm.interactive.response_invalid.tool_arguments_schema", continuable: true, working_ms: 3_000,
    } },
  ];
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
        retryAfterMs: null, canContinue: events.length === 3 };
    },
    turn: async ({ action, request }) => {
      assert.ok(action === "start");
      writes += 1;
      const receipt = { ...following, action: "start", disposition: "accepted", request_id: request.request_id,
        request_sha256: "a".repeat(64), text: request.text, model_option_ref: "fixture:model", attachment_ids: [], continuation_of: ref } as const;
      events.push({ eventId: id(34), sequence: 4, kind: "turn.command", payload: receipt },
        { eventId: id(35), sequence: 5, kind: "message", payload: {
          ...user, ...following, message_id: id(24), text: request.text, part_index: 0,
        } },
        { eventId: id(36), sequence: 6, kind: "turn.state", payload: { ...following, state: "waiting_model", code: null } });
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
    assert.deepEqual(items.map((row) => row.textContent), ["结果未确认", "我Original question", `${failure} · 等待插话接续`, "我Next question"]);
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

    const send = container.querySelector<HTMLButtonElement>('button[aria-label="插话接续本轮"]');
    assert.ok(send && !send.disabled);
    await act(async () => send.click());
    assertHistorical();

    events.push({ eventId: id(37), sequence: 7, kind: "message", payload: {
      ...user, ...following, role: "assistant", item_id: id(25), message_id: id(25), text: "Confirmed final summary", part_index: 0,
    } }, { eventId: id(38), sequence: 8, kind: "turn.state", payload: {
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
    assert.match(disclosure.textContent ?? "", /工具参数.*Next question/u);
    assert.doesNotMatch(disclosure.textContent ?? "", /Original question|Confirmed final summary|结果未确认/u);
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

test("a late stopped approval closes immediately and leaves queue control to the owner", { timeout: 5_000 }, async () => {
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
  const events: InteractiveEvent[] = [
    { eventId: id(67), sequence: 1, kind: "turn.state", payload: { ...ref, state: "waiting_approval", code: null } },
    { eventId: id(68), sequence: 2, kind: "approval.requested", payload: { ...identity, turn: ref, ref: "fixture.read", action: "tool",
      mode: "user_approval", expires_at_unix_ms: Date.now() + 30 * 60_000, preview: {} } },
  ];
  const decisions: InteractiveApprovalDecision[] = [];
  let writes = 0;
  let terminalRead: (() => void) | undefined;
  const unexpectedWrite = async () => { writes++; return assert.fail("Unexpected send or queue mutation"); };
  const runtime: InteractiveConversationRuntime = { ...interactiveConversationRuntime,
    modelOptions: async () => ({ default_model_option_ref: null, settings_revision: 1, catalog_revision: 1, options: [] }),
    readEvents: async (_scope, after) => {
      if (after === 2 && events.length > 2) terminalRead?.();
      return { events: events.slice(after), nextSequence: events.length, hasMore: false, tailIncomplete: false, retryAfterMs: null, queue };
    },
    resolveApproval: async (decision) => { decisions.push(decision); throw new DesktopRuntimeError("conversation.framework.approval_stopped", ""); },
    turn: unexpectedWrite,
    queue: { read: async () => queue, readReceipt: async () => null, mutate: unexpectedWrite },
  };
  const button = (label: string, region: Element = container) => [...region.querySelectorAll<HTMLButtonElement>("button")]
    .find((candidate) => candidate.textContent?.trim() === label);
  try {
    const state = createInteractiveSessionState();
    await act(async () => root.render(<InteractiveSession session={session} runtime={runtime} state={state} active />));
    const card = container.querySelector('[aria-label="操作审批"]');
    assert.ok(card);
    const allow = button("允许这次操作", card);
    assert.ok(allow && !allow.disabled);
    await act(async () => allow.click());
    assert.deepEqual(decisions, [{ ...scope, ...identity, decision: "approve" }]);
    assert.equal(card.querySelector('[role="status"]')?.textContent, "轮次已停止");
    assert.equal(button("允许这次操作", card), undefined);
    assert.equal(state.read().error, null);
    assert.equal(state.read().queueMutation, null);
    assert.equal(button("继续队列")?.disabled, true, "approval refusal is not an authoritative turn or queue transition");

    await act(async () => {
      const read = new Promise<void>((resolve) => { terminalRead = resolve; });
      events.push({ eventId: id(69), sequence: 3, kind: "turn.state", payload: { ...ref, state: "interrupted", code: null } },
        { eventId: id(70), sequence: 4, kind: "approval.resolved", payload: { ...identity, status: "stopped" } });
      await read;
    });
    assert.equal(button("继续队列")?.disabled, false);
    assert.match(container.querySelector('[aria-label="队列操作"]')?.textContent ?? "", /已暂停.*Queued follow-up/u);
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

test("partial answers stay in the work record while multipart delivery has one action toolbar", () => {
  const { message: final } = rows.at(-1)! as Extract<InteractiveTranscriptRow, { kind: "message" }>;
  const partial = { kind: "message", key: "partial", message: { ...final, item_id: id(53),
    channel: "partial_answer", text: "Stable earlier fragment" } } as const;
  const firstFinal = { kind: "message", key: "summary-one", message: { ...final, item_id: id(54), text: "First confirmed section" } } as const;
  const activeRows = [rows[0]!, partial];
  const falseFinal = new Map([[interactiveTurnKey(ref), { ...ref, state: "completed", code: null, final_item_id: id(53) } as const]]);
  assert.deepEqual(interactiveCompletedRounds(activeRows, falseFinal), []);
  const all = [...activeRows, firstFinal, rows.at(-1)!];
  const turns = new Map([[interactiveTurnKey(ref), { ...ref, state: "completed", code: null, working_ms: 2_000,
    final_item_ids: [id(54), id(6)], final_item_id: id(6) } as const]]);
  const html = renderToStaticMarkup(<InteractiveMessages rows={all} turns={turns} rounds={interactiveCompletedRounds(all, turns)}
    finalActions={(row, text) => <span data-boundary={row.message.item_id}>{text.replace(/\n+/gu, " / ")}</span>} />);
  assert.match(html, /<details.*阶段性答复.*Stable earlier fragment.*<\/details>.*First confirmed section.*Final answer.*data-boundary=.*First confirmed section \/ Final answer/u);
  assert.equal(html.match(/data-boundary/gu)?.length, 1);
});
