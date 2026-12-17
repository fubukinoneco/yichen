import { Profiler } from "react";
import { createRoot } from "react-dom/client";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../../src/modules/conversation/interactive-workbench.js";
import { fixtureHistoryPage, type FixtureHistoryFrame } from "./session-history-fixture.js";
import type { InteractiveSession as Session } from "../../src/platform/interactive-conversation-runtime.js";
import "../../src/design/tokens.css";
import "../../src/styles.css";
import "../../src/modules/conversation/conversation-surface.css";

const id = (value: number) => value.toString(16).padStart(32, "0");
const scope = { project_id: id(1), conversation_id: id(2) };
const separate = { ...scope, conversation_id: id(3) };
const longSession = { ...scope, conversation_id: id(4) };
const copyMode = location.hash === "#conversation-copy";
const linkMode = location.hash === "#conversation-links" || copyMode;
const workspaceId = linkMode ? "QA 空间/一" : "fixture";
const linkedSessions = [
  { id: id(5), uid: id(105), title: "引用来源", marker: "来源正文已就绪" },
  { id: id(6), uid: id(106), title: "同名验证会话", marker: "名称相同但不是链接目标" },
  { id: id(7), uid: id(107), title: "同名验证会话", marker: "这里只属于链接目标" },
];
const brokenLinkSession = { id: id(8), uid: id(108), title: "长历史导入会话", marker: "这段历史的预览仍然可读" };
if (linkMode && !copyMode) linkedSessions.push(brokenLinkSession);
type LinkedSession = typeof linkedSessions[number];
const shortAddress = ({ id: conversationId }: LinkedSession) => "yichen://wb/" + btoa(String.fromCharCode(
  ...conversationId.match(/../gu)!.map((byte) => Number.parseInt(byte, 16)))).replace(/\+/gu, "-").replace(/\//gu, "_").replace(/=+$/u, "") + "." + "A".repeat(16);
const legacyAddress = (row: LinkedSession) => `yichen://workbench/${encodeURIComponent(workspaceId)}/${scope.project_id}/${row.id}?agent_uid=${row.uid}`;
let holdNextSessionLink = false;
let releaseSessionLink: (() => void) | undefined;
type LinkFrame = { version: number; sequence: number; event_id: string; kind: string; payload: Record<string, unknown> };
const linkFrames = new Map<string, LinkFrame[]>();
function appendLink(conversation: string, kind: string, payload: Record<string, unknown>) {
  const list = linkFrames.get(conversation)!;
  list.push({ version: 1, sequence: list.length + 1, event_id: id(8100 + list.length), kind, payload });
}
const clipboardWrites: string[] = [];
if (linkMode && !copyMode) {
  Object.defineProperty(navigator, "clipboard", {
    configurable: true, value: { async writeText(value: string) { clipboardWrites.push(value); } },
  });
}
if (linkMode) {
  for (const row of linkedSessions) {
    linkFrames.set(row.id, []);
    const seed = { turn_id: id(8001), turn_epoch: id(8002) };
    const addresses = row.id !== linkedSessions[0]!.id || copyMode ? "" : "\n\n" + [
      `[旧链接](${legacyAddress(linkedSessions[2]!)})`,
      `[已失效链接](${shortAddress(linkedSessions[2]!).replace(/A$/u, "B")})`,
      `[损坏链接](yichen://wb/invalid)`,
      `[过长链接](yichen://wb/${"A".repeat(5000)})`,
      `[长历史导入](${shortAddress(brokenLinkSession)})`,
    ].join("\n\n");
    appendLink(row.id, "item.completed", { ...seed, item_id: id(8003), item_type: "assistant_message",
      channel: "final_answer", text: row.marker + addresses, part_index: 0, complete: true });
    appendLink(row.id, "turn.state", { ...seed, state: "completed", final_item_id: id(8003) });
  }
}
const copyTexts = {
  user: "  用户原文探针：第一段\n\n保留原来的第二段。  ",
  finalFirst: "**最终正文探针**\n\n保留 Markdown 原文。",
  finalLast: "第二条原答。\n\n```js\nconsole.log('原码');\n```\n",
  history: "历史正文探针\n\n" + "长文本保留。".repeat(6_800) + "\n\n历史尾段。 ",
  partial: "阶段答复探针：可以等后续，但这是独立的一段。",
  streaming: "正在生成的探针正文",
  firstRequest: id(8801),
  secondRequest: id(8802),
};
if (copyMode) {
  const source = linkedSessions[0]!.id;
  const final = { turn_id: id(8811), turn_epoch: id(8812) };
  const history = { turn_id: id(8821), turn_epoch: id(8822) };
  const failure = { turn_id: id(8831), turn_epoch: id(8832) };
  const waiting = { turn_id: id(8841), turn_epoch: id(8842) };
  const send = (turnRef: typeof final, request_id: string, body: string) => appendLink(source, "turn.command", {
    ...turnRef, action: "start", disposition: "accepted", request_id, request_sha256: "c".repeat(64),
    text: body, model_option_ref: "fixture:model", attachment_ids: [],
  });
  send(final, copyTexts.firstRequest, copyTexts.user);
  appendLink(source, "item.completed", { ...final, item_id: id(8813), item_type: "user_message", text: copyTexts.user, part_index: 0, complete: true });
  appendLink(source, "item.completed", { ...final, item_id: id(8814), item_type: "assistant_message", channel: "final_answer",
    text: copyTexts.finalFirst, part_index: 0, complete: true });
  for (const [part_index, text] of [copyTexts.finalLast.slice(0, 7), copyTexts.finalLast.slice(7)].entries()) {
    appendLink(source, "item.completed", { ...final, item_id: id(8815), item_type: "assistant_message", channel: "final_answer",
      text, part_index, complete: part_index === 1 });
  }
  appendLink(source, "turn.state", { ...final, state: "completed", final_item_id: id(8815), final_item_ids: [id(8814), id(8815)] });
  send(history, copyTexts.secondRequest, "读取另一条历史记录。");
  appendLink(source, "message", { ...history, role: "assistant", message_id: id(8823), text: copyTexts.history, part_index: 0, complete: true });
  appendLink(source, "turn.state", { ...history, state: "completed" });
  appendLink(source, "turn.state", { ...failure, state: "failed", code: "llm.provider_response_failed" });
  appendLink(source, "item.completed", { ...waiting, item_id: id(8843), item_type: "assistant_message", channel: "partial_answer",
    text: copyTexts.partial, part_index: 0, complete: true });
  appendLink(source, "item.completed", { ...waiting, item_id: id(8844), item_type: "assistant_message", channel: "final_answer",
    text: copyTexts.streaming, part_index: 0, complete: false });
  appendLink(source, "turn.state", { ...waiting, state: "waiting_approval" });
  appendLink(source, "approval.requested", { ...waiting, approval_id: id(8845), action_sha256: "a".repeat(64), permission_revision: "b".repeat(64),
    action: "验证只读审批", ref: "workbench.fixture.read", mode: "user_approval", expires_at_unix_ms: Date.now() + 3_600_000,
    preview: { operation: "read_text", access: "read", target: "fixture.txt" } });
}
const turn = { turn_id: id(10), turn_epoch: id(11) };
const next = { turn_id: id(20), turn_epoch: turn.turn_epoch };
const compactTurn = { ...turn, turn_id: id(50) };
const model = "fixture:model";
const modelOption = { model_option_ref: model, display_name: "验证模型", operations: ["chat"],
  capabilities: [], enabled: true, selectable: true, health: "healthy" };
const smallerModel = { ...modelOption, model_option_ref: "fixture:shorter", display_name: "较小渠道", conversation_window_tokens: 512_000,
  channel_window_tokens: 64_000, channel_window_source: "configured_context_window", input_limit_tokens: 58_240 };
const text = "长正文必须完整保留。".repeat(64);
const first = { ...next, entry_id: id(21), text, model_option_ref: model, attachment_ids: [] };
const second = { turn_id: id(22), turn_epoch: turn.turn_epoch, entry_id: id(23), text: "检查第二项", model_option_ref: model, attachment_ids: [id(30)] };
const commentary = { ...turn, item_id: id(12), item_type: "assistant_message", channel: "commentary" };
const answer = { ...turn, item_id: id(13), item_type: "assistant_message", channel: "final_answer" };
const fence = String.fromCharCode(96).repeat(3);
const frames: FixtureHistoryFrame[] = [];
const otherFrames: FixtureHistoryFrame[] = [];
let failNextActivation = false;
const clock = id(81);
const unix = 1_750_000_000_000;
const start = (segment_id: string, kind: string, links: Record<string, string>, offset: number | null = null) => ({
  ...turn, segment_id, clock_epoch: clock, kind, state: "open", ...links, start_unix_ms: offset === null ? null : unix + offset,
  start_offset_ms: offset, end_offset_ms: null, duration_ms: null,
});
const finish = (segment: ReturnType<typeof start>, offset: number, end: number, outcome: string) => ({
  ...segment, state: "completed", outcome, start_unix_ms: unix + offset, start_offset_ms: offset, end_offset_ms: end, duration_ms: end - offset,
});
const modelSpan = start(id(82), "model", { model_step_id: id(44) });
const effect = id(83);
const toolSpan = start(id(84), "tool", { tool_effect_id: effect, tool_attempt_id: id(85) });
const stopped = start(id(86), "model", { model_step_id: id(87) });
const recovery = start(id(89), "model", { model_step_id: id(88) });
const backup = { backup_ref: "c".repeat(64), original_sha256: "d".repeat(64), relative_file: "docs/original.txt", size_bytes: 18, saved_at_unix_ms: unix };
const backup2 = { ...backup, backup_ref: "b".repeat(64), relative_file: "notes/another.txt" };
let projectUsageCalls = 0;
const longHistory: { version: number; sequence: number; event_id: string; kind: string; payload: unknown }[] = [];
const appendLong = (kind: string, payload: unknown) =>
  longHistory.push({ version: 1, sequence: longHistory.length + 1, event_id: id(4000 + longHistory.length), kind, payload });
const longTurn = { ...turn, turn_id: id(2000) };
const longToolId = id(2001);
const longApproval = { approval_id: id(2002), action_sha256: "e".repeat(64), permission_revision: "f".repeat(64),
  ...longTurn, action: "长历史工具审批", ref: "workbench.fixture.long_tool", mode: "user_approval",
  expires_at_unix_ms: Date.now() + 3_600_000, preview: { operation: "read", access: "read" } };
let releaseLong: (() => void) | undefined;
let heldLong = false;
let denyLong = false;
let longFlight = 0;
let maxLongFlight = 0;
const longTool = { ...longTurn, effect_id: longToolId, descriptor_ref: "workbench.fixture.long_tool", state: "waiting_approval" };
const oldTool = { ...longTurn, effect_id: id(2003), descriptor_ref: "workbench.fixture.old_tool", state: "completed" };
const oldToolSpan = { ...start(id(2004), "tool", { tool_effect_id: oldTool.effect_id, tool_attempt_id: id(2005) }), ...longTurn };
appendLong("turn.state", { ...longTurn, state: "waiting_approval" });
appendLong("approval.requested", longApproval);
appendLong("tool.state", oldTool);
appendLong("effect.state", { ...longTurn, timing: [oldToolSpan] });
appendLong("timing.segment", finish(oldToolSpan, 7, 17, "succeeded"));
appendLong("item.completed", { ...longTurn, item_id: id(2006), item_type: "assistant_message", channel: "commentary",
  text: fence + "plan\n历史第一条规划。\n" + fence, part_index: 0, complete: true });
appendLong("model.usage", { ...longTurn, step_id: id(2007), kind: "model", status: "reported", input_tokens: 7, output_tokens: 3,
  total_tokens: 10, cached_input_tokens: 0, reasoning_output_tokens: null, elapsed_ms: 20, first_token_ms: null, decode_ms: null });
for (let index = 1; index <= 360; index += 1) {
  appendLong("item.completed", { ...longTurn, item_id: id(2100 + index), item_type: "assistant_message", text: "历史记录 " + index,
    part_index: 0, complete: true });
  if (index === 308) appendLong("tool.state", longTool);
}
appendLong("model.usage", { ...longTurn, step_id: id(2999), kind: "approval_review", approval_id: longApproval.approval_id, status: "unknown",
  input_tokens: null, output_tokens: null, total_tokens: null, cached_input_tokens: null, reasoning_output_tokens: null,
  elapsed_ms: null, first_token_ms: null, decode_ms: null });
let liveRevision = 1;
let liveItems: unknown[] = [{ ...answer, text: "正在生成真实快照" }];
let paused = true;
let revision = 1;
let entries = [first, second];
let loss = false;
let hideReceipt = false;
let holdCurrentRead = false;
let releaseCurrentRead: (() => void) | undefined;
const receipts = new Map<string, unknown>();
type Request = Readonly<{ protocol_version: unknown; command_id: string; trace: unknown; payload: Record<string, unknown> }>;
const calls: { name: string; payload: Record<string, unknown> }[] = [];
const projects = [{ project_id: scope.project_id, title: "验证项目", parent_project_id: null, revision: 1, has_directory: true,
  created_at_unix_ms: 1, updated_at_unix_ms: 1, capabilities: { create_session: true, create_project: true, rename: true, delete: true } }];
const emit = (kind: string, payload: unknown) => frames.push({ version: 1, sequence: frames.length + 1, event_id: id(100 + frames.length), kind, payload });
const snapshot = (preview = true) => ({ revision, paused, entries: entries.map((entry) => ({ ...entry, text: preview ? entry.text.slice(0, 256) : entry.text })) });
const approval = { approval_id: id(40), action_sha256: "a".repeat(64), permission_revision: "b".repeat(64),
  action: "执行测试工具", ref: "workbench.fixture.read", mode: "auto_review", expires_at_unix_ms: Date.now() + 3_600_000, preview: { action: "read" } };
const approvalSpan = start(id(90), "approval", { approval_id: approval.approval_id }, 1950);
const humanSpan = start(id(91), "approval", { approval_id: approval.approval_id }, 2370);
const context = { ...turn, window_tokens: null, input_limit_tokens: 13_516, output_reserve_tokens: 2_048,
  soft_limit_tokens: 12_164, input_tokens: null, media_tokens: null, source: "media_unverified", window_source: "unknown" };
emit("turn.state", { ...turn, state: "waiting_model" });
emit("effect.state", { ...turn, effect_id: id(44), state: "dispatching", timing: [modelSpan] });
emit("item.started", { ...turn, item_id: id(14), item_type: "user_message" });
emit("item.completed", { ...turn, item_id: id(14), item_type: "user_message", text: "检查本次模型回复与上下文。", part_index: 0, complete: true });
emit("context.state", context);
emit("queue.state", snapshot());
emit("item.completed", { ...commentary, text: "模型中间说明，不是最终答案。", part_index: 0, complete: true });
emit("item.completed", { ...commentary, item_id: id(15), text: fence + "plan\n读取已授权文件并报告结果。\n" + fence, part_index: 0, complete: true });
emit("item.started", answer);

const fixture = {
  calls,
  clipboardWrites,
  holdLink() { holdNextSessionLink = true; },
  get linkHeld() { return releaseSessionLink !== undefined; },
  releaseLink() { releaseSessionLink?.(); releaseSessionLink = undefined; },
  copyTexts,
  longText: text,
  firstId: first.entry_id,
  secondId: second.entry_id,
  settle() {
    emit("timing.segment", finish(modelSpan, 0, 1900, "succeeded"));
    emit("tool.state", { ...turn, effect_id: effect, descriptor_ref: "workbench.fixture.read", state: "running" });
    emit("effect.state", { ...turn, effect_id: id(85), state: "dispatching", timing: [toolSpan] });
    emit("timing.segment", finish(toolSpan, 600, 1500, "succeeded"));
    emit("tool.state", { ...turn, effect_id: effect, descriptor_ref: "workbench.fixture.read", state: "completed" });
    emit("timing.segment", stopped);
    emit("timing.segment", { ...stopped, state: "interrupted", outcome: "not_executed" });
    emit("timing.segment", recovery);
    emit("timing.segment", { ...recovery, state: "unknown", outcome: "unknown" });
    emit("item.completed", { ...answer, text: "唯一的最终回答。", part_index: 0, complete: false });
    emit("item.completed", { ...answer, text: "持久记录不含实时快照。", part_index: 1, complete: true });
    emit("model.usage", { ...turn, step_id: id(44), kind: "model", status: "reported", input_tokens: 31, output_tokens: 12,
      total_tokens: 43, cached_input_tokens: 0, reasoning_output_tokens: null, elapsed_ms: 1900, first_token_ms: 700, decode_ms: null });
    emit("turn.state", { ...turn, state: "waiting_approval" });
    emit("approval.requested", { ...approval, timing: [approvalSpan] });
    liveItems = [];
    liveRevision += 1;
  },
  beginElsewhere() {
    otherFrames.push({ version: 1, sequence: 1, event_id: id(5011), kind: "turn.state", payload: { turn_id: id(5010), turn_epoch: turn.turn_epoch, state: "waiting_model" } });
  },
  finishElsewhere() {
    const other = { turn_id: id(5010), turn_epoch: turn.turn_epoch };
    otherFrames.push({ version: 1, sequence: 2, event_id: id(5012), kind: "item.completed", payload: { ...other,
      item_id: id(5014), item_type: "assistant_message", channel: "final_answer", text: "另一会话独立完成。", part_index: 0, complete: true } },
    { version: 1, sequence: 3, event_id: id(5013), kind: "turn.state", payload: { ...other, state: "completed" } });
  },
  failNextQueuedTurn() { failNextActivation = true; },
  escalate() {
    emit("approval.requested", { ...approval, mode: "user_approval", reason_code: "review_unavailable",
      timing: [finish(approvalSpan, 1950, 2370, "escalated"), humanSpan] });
  },
  loseNextWrite() { loss = true; hideReceipt = true; },
  revealReceipt() { hideReceipt = false; },
  get longHeld() { return heldLong; },
  get maxLongFlight() { return maxLongFlight; },
  get longSequence() { return longHistory.length; },
  releaseLong() { releaseLong?.(); },
  denyLong() { denyLong = true; },
  advanceLong() {
    appendLong("item.completed", { ...longTurn, item_id: id(2500), item_type: "assistant_message",
      text: "历史会话实时消息", part_index: 0, complete: true });
  },
  holdCurrent() { holdCurrentRead = true; },
  get currentHeld() { return releaseCurrentRead !== undefined; },
  releaseCurrent() { releaseCurrentRead?.(); releaseCurrentRead = undefined; },
};
const host = window as unknown as { __TAURI_INTERNALS__: unknown; codexFixture: typeof fixture };
host.codexFixture = fixture;
host.__TAURI_INTERNALS__ = { invoke: async (name: string, { request }: { request: Request }) => {
  const { payload } = request;
  calls.push({ name, payload });
  const fail = (code: string) => ({ protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
    outcome: { status: "failed", error: { code } } });
  let data: unknown;
  if (name === "conversation_framework_project_list") {
    data = { projects, next_cursor: null };
  } else if (name === "conversation_framework_project_create") {
    const project = { ...projects[0]!, project_id: id(9750 + projects.length), title: String(payload.title), has_directory: false };
    projects.push(project);
    data = { project, mutation_id: payload.mutation_id };
  } else if (linkMode && name === "conversation_framework_session_list") {
    data = { sessions: linkedSessions.map(linkedSession), next_cursor: null };
  } else if (linkMode && name === "conversation_framework_session_link_copy") {
    const row = linkedSessions.find((row) => row.id === payload.conversation_id);
    if (row === undefined || payload.project_id !== scope.project_id || payload.owner_epoch !== 1) return fail("conversation.framework.session_link_unavailable");
    data = { link: shortAddress(row) };
  } else if (linkMode && name === "conversation_framework_session_link_resolve") {
    if (holdNextSessionLink) {
      holdNextSessionLink = false;
      await new Promise<void>((resolve) => { releaseSessionLink = resolve; });
    }
    const row = linkedSessions.find((row) => payload.link === shortAddress(row) || payload.link === legacyAddress(row));
    if (row === undefined) return fail("conversation.framework.session_link_unavailable");
    data = { session: linkedSession(row) };
  } else if (name === "conversation_framework_session_list") {
    data = { sessions: [session(false), session(true), { ...session(true), title: "长历史会话",
      session: { ...session(true).session, conversation_id: longSession.conversation_id } }], next_cursor: null };
  } else if (name === "conversation_framework_agent_view") {
    const uid = linkMode ? linkedSessions.find((row) => row.id === payload.conversation_id)?.uid : id(1010);
    if (!uid) throw new Error("Unknown synthetic session for agent view");
    data = { self: { agent_uid: uid, display_name: "本会话", role: "general", state: "idle", turn_id: null },
      manager_uid: null, children: [], active_peers: [], remaining: 0, next_cursor: null };
  } else if (name === "conversation_framework_project_usage") {
    projectUsageCalls += 1;
    data = { project_id: payload.project_id, partial: true, totals: {
      input_tokens: 110, output_tokens: 46, total_tokens: projectUsageCalls > 1 ? 160 : 156, cached_input_tokens: 0, reasoning_output_tokens: null,
    }, coverage: { input_tokens: 2, output_tokens: 2, total_tokens: 2, cached_input_tokens: 1, reasoning_output_tokens: 0 },
    requests: { total: 3, reported: 2, unreported: 0, unknown: 1, model: 1, compaction: 1, approval_review: 1 },
    sources: { live: 1, retired: 1, incomplete: 1 } };
  } else if (name === "conversation_framework_engineering_backups_list") {
    data = payload.conversation_id === scope.conversation_id ? payload.before === undefined ? { backups: [backup], next_before: backup.backup_ref }
      : { backups: [backup2], next_before: null } : { backups: [], next_before: null };
  } else if (name === "conversation_framework_engineering_backup_export") {
    if (payload.backup_ref === backup.backup_ref) {
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace,
        outcome: { status: "failed", error: { code: "conversation.framework.engineering_backup_export_unknown" } } };
    }
    data = { request_id: payload.request_id, status: "saved", display_name: "recovered.txt", size_bytes: backup2.size_bytes };
  } else if (linkMode && name === "conversation_framework_session_history_read") {
    const all = linkFrames.get(String(payload.conversation_id));
    if (!all || payload.project_id !== scope.project_id) throw new Error("Unrecognized link fixture scope");
    if (payload.conversation_id === brokenLinkSession.id && payload.mode !== "preview") return fail("conversation.framework.history_unavailable");
    data = fixtureHistoryPage(payload, all);
  } else if (name === "conversation_framework_session_history_read") {
    const current = payload.conversation_id === scope.conversation_id;
    const long = payload.conversation_id === longSession.conversation_id;
    if (current && holdCurrentRead) {
      holdCurrentRead = false;
      await new Promise<void>((resolve) => { releaseCurrentRead = resolve; });
    }
    if (long && payload.mode !== "before") {
      longFlight += 1;
      maxLongFlight = Math.max(maxLongFlight, longFlight);
      try {
        if (payload.mode === "current" && !heldLong) {
          heldLong = true;
          await new Promise<void>((resolve) => { releaseLong = resolve; });
        }
        if (payload.wait_ms !== undefined) {
          await new Promise<void>((resolve) => window.setTimeout(resolve, 100));
        }
      } finally { longFlight -= 1; }
    }
    if (long && denyLong) throw "conversation.framework.session_denied";
    const source = current ? frames : long ? longHistory : otherFrames;
    data = fixtureHistoryPage(payload, source, {
      queue: current ? snapshot() : long ? { revision: 2, paused: true, entries: [{ ...second, text: "长历史排队草稿", attachment_ids: [] }] }
        : { revision: 0, paused: false, entries: [] },
      liveRevision: current ? liveRevision : 0, liveItems: current ? liveItems : [],
      supplementalReceipt: (requestId) => hideReceipt ? null : receipts.get(requestId) ?? null, knownMissing: !hideReceipt,
    });
  } else if (name === "llm_workbench_control_snapshot") {
    data = { schema_version: "2.0", operation: "llm.control.snapshot.result", settings: { settings_revision: 1 },
      model_settings: { default_main_model_ref: model }, model_options: { options: [modelOption], settings_revision: 1, catalog_revision: 1 } };
  } else if (name === "llm_interactive_model_options") {
    data = { default_model_option_ref: model, options: [modelOption, smallerModel], settings_revision: 1, catalog_revision: 1 };
  } else if (name === "llm_interactive_queue_list") {
    data = snapshot(false);
  } else if (name === "llm_interactive_queue_receipt" || name === "llm_interactive_context_receipt") {
    data = { receipt: hideReceipt ? null : receipts.get(String(payload.request_id)) ?? null };
  } else if (name === "conversation_framework_approval_resolve") {
    if (payload.conversation_id === longSession.conversation_id) {
      const last = { ...longApproval, status: payload.decision === "approve" ? "approved" : "denied" };
      appendLong("approval.resolved", last);
      appendLong("tool.state", { ...longTool, state: "completed" });
      appendLong("turn.state", { ...longTurn, state: "completed" });
      return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data: last } };
    }
    data = { ...approval, status: payload.decision === "approve" ? "approved" : "denied" };
    emit("approval.resolved", { ...data as object, timing: [finish(humanSpan, 2370, 3000, payload.decision === "approve" ? "approved" : "denied")] });
    emit("turn.state", { ...turn, state: "completed" });
  } else if (name === "llm_interactive_context_compact") {
    data = { ...compactTurn, request_id: payload.request_id, request_sha256: "c".repeat(64), action: "context.compact", disposition: "accepted", model_option_ref: model };
    receipts.set(String(payload.request_id), data);
    emit("turn.command", data);
    const compression = { ...start(id(92), "compaction", { model_step_id: id(71) }), ...compactTurn };
    emit("effect.state", { ...compactTurn, timing: [compression] });
    emit("compaction.state", { ...compactTurn, state: "started", before_tokens: 11930 });
    emit("model.usage", { ...compactTurn, step_id: id(71), kind: "compaction", status: "reported", input_tokens: 120, output_tokens: 28,
      total_tokens: 148, cached_input_tokens: null, reasoning_output_tokens: null, elapsed_ms: 950, first_token_ms: null, decode_ms: null });
    emit("rollout.compacted", {});
    emit("timing.segment", finish(compression, 3400, 4350, "succeeded"));
    emit("compaction.state", { ...compactTurn, state: "completed", before_tokens: 11930, after_tokens: 5080, checkpoint_id: id(70) });
    emit("context.state", { ...context, ...compactTurn, window_tokens: 512000, input_tokens: 5080, media_tokens: 0,
      input_limit_tokens: 478208, output_reserve_tokens: 8192, soft_limit_tokens: 430387, source: "estimated", window_source: "official_openai_snapshot" });
    emit("turn.state", { ...compactTurn, state: "completed" });
  } else if (linkMode && name === "llm_interactive_turn_start") {
    const source = linkedSessions[0]!.id;
    if (payload.conversation_id !== source || payload.project_id !== scope.project_id) throw new Error("Wrong source chat");
    const follow = { turn_id: id(8201), turn_epoch: id(8202) };
    data = { ...follow, action: "start", disposition: "accepted", request_id: payload.request_id,
      request_sha256: "c".repeat(64), text: payload.text, model_option_ref: payload.model_option_ref ?? model, attachment_ids: [] };
    appendLink(source, "item.completed", { ...follow, item_id: id(8203), item_type: "user_message", text: payload.text, part_index: 0, complete: true });
    appendLink(source, "item.completed", { ...follow, item_id: id(8204), item_type: "assistant_message", channel: "final_answer",
      text: "已收到：" + String(payload.text), part_index: 0, complete: true });
    appendLink(source, "turn.state", { ...follow, state: "completed", final_item_id: id(8204) });
  } else if (name === "llm_interactive_turn_start") {
    const follow = { turn_id: id(8700), turn_epoch: turn.turn_epoch };
    data = { ...follow, action: "start", disposition: "accepted", request_id: payload.request_id,
      request_sha256: "c".repeat(64), text: payload.text, model_option_ref: payload.model_option_ref ?? model, attachment_ids: [] };
    emit("turn.command", data);
    emit("item.completed", { ...follow, item_id: id(8701), item_type: "user_message", text: payload.text, part_index: 0, complete: true });
    emit("item.completed", { ...answer, ...follow, item_id: id(8702), text: "已按更正后的题目作答。", part_index: 0, complete: true });
    emit("turn.state", { ...follow, state: "completed" });
  } else if (name === "llm_interactive_turn_queue") {
    const entry = { turn_id: id(24), turn_epoch: turn.turn_epoch, entry_id: id(25), text: String(payload.text),
      model_option_ref: model, attachment_ids: [] };
    entries.push(entry);
    revision += 1;
    data = { request_id: payload.request_id, request_sha256: "c".repeat(64), action: "queue", disposition: "queued",
      turn_id: entry.turn_id, turn_epoch: entry.turn_epoch, entry_id: entry.entry_id, text: entry.text, model_option_ref: model, revision };
    receipts.set(String(payload.request_id), data);
    emit("queue.state", snapshot());
  } else if (name === "llm_interactive_queue_update" || name === "llm_interactive_queue_reorder" ||
      name === "llm_interactive_queue_remove" || name === "llm_interactive_queue_start") {
    if (payload.expected_revision !== revision) throw new Error("stale fixture queue request");
    const action = name.slice("llm_interactive_queue_".length);
    const starting = action === "start" ? entries.find((entry) => (payload.entry_id ?? entries[0]?.entry_id) === entry.entry_id) : undefined;
    if (action === "update") entries = entries.map((entry) => entry.entry_id === payload.entry_id ? { ...entry, text: String(payload.text) } : entry);
    if (action === "reorder") entries = (payload.entry_ids as string[]).flatMap((entryId) => entries.filter((entry) => entry.entry_id === entryId));
    if (action === "remove" || starting !== undefined) entries = entries.filter((entry) => entry.entry_id !== (starting?.entry_id ?? payload.entry_id));
    paused = entries.length > 0 && starting === undefined;
    revision += 1;
    const activated = starting === undefined ? undefined : { turn_id: starting.turn_id, turn_epoch: starting.turn_epoch };
    data = { request_id: payload.request_id, request_sha256: "c".repeat(64), action: "queue." + action,
      disposition: activated === undefined ? "applied" : "accepted", revision, ...activated };
    receipts.set(String(payload.request_id), data);
    emit("queue.state", { ...snapshot(), ...(activated === undefined ? {} : { activated }) });
    if (activated !== undefined) {
      emit("item.completed", { ...activated, item_id: starting!.entry_id, item_type: "user_message", text: starting!.text,
        part_index: 0, complete: true, attachment_ids: starting!.attachment_ids });
      emit("turn.state", failNextActivation
        ? { ...activated, state: "failed", code: "llm.provider_response_failed" }
        : { ...activated, state: "interrupted" });
      failNextActivation = false;
      if (entries.length > 0) {
        paused = true;
        revision += 1;
        emit("queue.state", snapshot());
      }
    }
    if (loss) { loss = false; throw new Error("fixture ACK lost"); }
  } else {
    throw new Error("Unexpected fixture IPC: " + name);
  }
  return { protocol_version: request.protocol_version, command_id: request.command_id, trace: request.trace, outcome: { status: "succeeded", data } };
} };

const session = (secondary: boolean): Session => ({
  project_id: scope.project_id, logical_project: false, owner_epoch: 1, permission_mode: "auto_review",
  session: { authority: "workbench", source_workspace_id: workspaceId, conversation_id: secondary ? separate.conversation_id : scope.conversation_id },
  target: { kind: "workbench" }, title: secondary ? "另一个会话" : "Codex 会话", state: "open", revision: 1,
  created_at_unix_ms: 1, updated_at_unix_ms: 1, capabilities: { send: true, rename: true, close: true },
});
const linkedSession = (row: LinkedSession): Session => ({ ...session(true), title: row.title,
  session: { ...session(true).session, conversation_id: row.id } });

function Fixture() {
  return <main className="ui-next" style={{ position: "relative", minWidth: 0, height: "100dvh", color: "var(--color-text-primary)", background: "var(--color-surface-panel)",
    ["--next-top" as string]: "36px", ["--next-rail" as string]: "0px", ["--next-sidebar" as string]: "0px",
    ["--next-line" as string]: "var(--color-border-subtle)", ["--visual-systemSubpage-color" as string]: "var(--color-surface-panel)",
    ["--visual-systemSubpage-text" as string]: "var(--color-text-primary)" }}>
    <InteractiveConversationProvider active workspaceId={workspaceId} nativeFilesAvailable>
      <header style={{ display: "flex", alignItems: "center", gap: 12, height: 36, paddingInline: 12 }}><strong>对话工作台</strong>
        <details><summary>切换会话</summary><div style={{ position: "fixed", zIndex: 30, top: 36, left: 0, width: 220,
          maxHeight: "70dvh", overflow: "auto", background: "var(--color-surface-content)" }}><InteractiveWorkbenchSidebar /></div></details>
      </header>
      <InteractiveWorkbenchPage localAvailable userAvatar={<span data-fixture-avatar>验</span>} />
    </InteractiveConversationProvider>
  </main>;
}

createRoot(document.getElementById("root")!).render(
  <Profiler id="interactive-workbench-browser" onRender={() => {}}><Fixture /></Profiler>,
);
