import assert from "node:assert/strict";
import { test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { siblingCreationSequence } from "../src/modules/conversation/interactive-directory.js";
import { InteractiveMessages, interactiveTurnStatus } from "../src/modules/conversation/interactive-messages.js";
import { interactiveCompletedRounds } from "../src/modules/conversation/interactive-rounds.js";
import { InteractiveApprovalCard, type ApprovalDisplayLanguage } from "../src/modules/conversation/interactive-approval-card.js";
import { InteractiveQuestionCard } from "../src/modules/conversation/interactive-question-card.js";
import { interactiveApprovalClosure, interactiveMutationUnconfirmed, type InteractiveApprovalDecisionState } from "../src/modules/conversation/interactive-session-state.js";
import { currentInteractiveQuestion, emptyInteractiveTranscript, hasInteractiveWork, hasNoInteractiveReceiptAtTail, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
import { checkedInteractiveEventPage, checkedInteractiveReceipt, createInteractiveConversationRuntime, validInteractiveTitle } from "../src/platform/interactive-conversation-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const hash = (value: number) => value.toString(16).padStart(64, "0");
const turn = { turn_id: id(1), turn_epoch: id(2) };
const scope = { project_id: id(3), conversation_id: id(4) };
const receipt = { ...turn, request_id: id(5), request_sha256: hash(6), action: "start", disposition: "accepted", model_option_ref: "model:example", text: "question" };
const event = (sequence: number, kind: string, payload: unknown) => ({ version: 1, sequence, event_id: id(500 + sequence), kind, payload });
const page = (after: number, ...events: ReturnType<typeof event>[]) =>
  checkedInteractiveEventPage({ events, next_sequence: after + events.length, has_more: false, tail_incomplete: false }, after, 50);

test("local stop wait requires a complete tail without the original interrupt receipt", () => {
  const stop = { ...turn, action: "interrupt", request_id: id(20), request_sha256: hash(21), disposition: "accepted" };
  const transcript = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "turn.command", stop)));
  assert.equal(hasNoInteractiveReceiptAtTail(transcript, stop.request_id), false);
  assert.equal(hasNoInteractiveReceiptAtTail(transcript, id(22)), true);
  assert.equal(hasNoInteractiveReceiptAtTail({ ...transcript, hasMore: true }, id(22)), false);
  assert.equal(hasNoInteractiveReceiptAtTail({ ...transcript, tailIncomplete: true }, id(22)), false);
});

test("native turn adapter checks request identity, selected model and in-flight target epoch", () => {
  const request = { ...scope, request_id: receipt.request_id, text: receipt.text, model_option_ref: receipt.model_option_ref };
  assert.equal(checkedInteractiveReceipt({ action: "start", request }, receipt).turn_id, turn.turn_id);
  assert.equal(checkedInteractiveReceipt({ action: "start", request: { ...request, without_plugins: true } },
    { ...receipt, without_plugins: true }).action, "start");
  assert.throws(() => checkedInteractiveReceipt({ action: "start", request: { ...request, without_plugins: true } }, receipt));
  assert.throws(() => checkedInteractiveReceipt({ action: "queue", request }, { ...receipt, action: "queue", without_plugins: true }));
  assert.throws(() => checkedInteractiveReceipt({ action: "start", request }, { ...receipt, model_option_ref: "model:wrong" }), /Desktop runtime command failed/u);
  const targeted = { ...scope, request_id: id(8), expected_turn_id: turn.turn_id, expected_turn_epoch: turn.turn_epoch };
  assert.throws(() => checkedInteractiveReceipt({ action: "interrupt", request: targeted }, {
    ...receipt, request_id: targeted.request_id, action: "interrupt", turn_epoch: id(99),
  }));
  assert.equal(checkedInteractiveReceipt({ action: "queue", request }, { ...receipt, action: "queue" }).disposition, "accepted");
  const queued = checkedInteractiveReceipt({ action: "queue", request }, { ...receipt, action: "queue", disposition: "queued",
    revision: 7, entry_id: id(9) });
  assert.equal(queued.action === "queue" && queued.revision, 7);
  assert.throws(() => checkedInteractiveReceipt({ action: "queue", request }, { ...receipt, action: "queue", disposition: "queued", revision: 7 }));
});

test("clarification replies bind the original turn, question, and option without inheriting an approval", () => {
  const source = { turn_id: id(700), turn_epoch: id(701), question_id: id(702) };
  const request = { ...scope, request_id: receipt.request_id, text: "", model_option_ref: receipt.model_option_ref,
    question_reply: { ...source, option_id: "b" as const } };
  const returned = { ...receipt, question_reply: request.question_reply, text: "Keep the original" };
  assert.equal(checkedInteractiveReceipt({ action: "start", request }, returned).action, "start");
  for (const reply of [undefined, { ...request.question_reply, turn_epoch: id(1) },
    { ...request.question_reply, question_id: id(2) }, { ...request.question_reply, option_id: "a" }]) {
    assert.throws(() => checkedInteractiveReceipt({ action: "start", request }, { ...returned, question_reply: reply }));
  }
  assert.throws(() => checkedInteractiveReceipt({ action: "start", request }, { ...returned, attachment_ids: [id(703)] }));
  const typed = { ...request, text: "Use the new name", question_reply: source };
  assert.equal(checkedInteractiveReceipt({ action: "start", request: typed }, { ...receipt, question_reply: source, text: typed.text }).action, "start");
  assert.throws(() => checkedInteractiveReceipt({ action: "start", request: typed }, { ...receipt, question_reply: source }));
});

test("a cold suffix leaves an unmatched first input neutral until its exact question reply is loaded", () => {
  const source = { turn_id: id(700), turn_epoch: id(701), question_id: id(702) };
  const answer = { ...receipt, question_reply: source, answer_source: "beichen", text: "Use the new name" };
  const item = { ...turn, item_id: receipt.request_id, item_type: "user_message", text: answer.text, part_index: 0, complete: true };
  const suffix = page(1, event(2, "item.started", { ...turn, item_id: item.item_id, item_type: item.item_type }),
    event(3, "item.completed", item),
    event(4, "item.completed", { ...item, item_id: id(703), text: "My later input" }));
  const render = (view: ReturnType<typeof emptyInteractiveTranscript>) =>
    renderToStaticMarkup(createElement(InteractiveMessages, { rows: view.rows }));
  const cold = mergeInteractiveEvents({ ...emptyInteractiveTranscript(), cursor: 1,
    history: { startSequence: 1, confirmed: true, events: suffix.events } }, suffix);
  const coldMarkup = render(cold);
  assert.match(coldMarkup, /<strong>会话输入<\/strong>.*Use the new name.*<strong>我<\/strong>.*My later input/su);
  assert.doesNotMatch(coldMarkup, /北辰代答/u);

  const readAnswer = (raw: unknown) => mergeInteractiveEvents(
    mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "turn.command", raw))), suffix);
  const restored = readAnswer(answer);
  assert.match(render(restored), /<strong>北辰代答<\/strong>.*Use the new name.*<strong>我<\/strong>.*My later input/su);
  for (const raw of [
    { ...answer, answer_source: undefined },
    { ...answer, answer_source: "other" },
    { ...answer, question_reply: undefined },
    { ...answer, turn_epoch: id(704) },
  ]) {
    const markup = render(readAnswer(raw));
    assert.match(markup, /<strong>我<\/strong>.*Use the new name/su);
    assert.doesNotMatch(markup, /北辰代答|会话输入/u);
  }
});

test("a valid clarification stays outside folded work; malformed optional metadata does not break conversation history", () => {
  const item = id(710);
  const question = { question_id: item, prompt: "Which <layout>?", options: [{ option_id: "a", label: "Compact" }, { option_id: "b", label: "Spacious" }] };
  const completed = { ...turn, state: "completed", final_item_id: item, working_ms: 1_000, workbench_question: question };
  const transcript = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "item.completed", { ...turn, item_id: item, item_type: "assistant_message", channel: "final_answer",
      text: "I need one detail.", part_index: 0, complete: true }),
    event(2, "turn.state", completed)));
  const active = currentInteractiveQuestion(transcript);
  assert.equal(active?.question.question_id, item);
  const rounds = interactiveCompletedRounds(transcript.rows, transcript.turns, transcript.receipts);
  assert.equal(rounds[0]?.workIndexes.length, 0);
  const html = renderToStaticMarkup(createElement(InteractiveMessages, { rows: transcript.rows, turns: transcript.turns, rounds,
    renderQuestion: (row) => createElement(InteractiveQuestionCard, { row, current: true, answered: false, allowed: true, onAnswer() {} }) }));
  assert.match(html, /I need one detail\..*Which &lt;layout&gt;\?.*Compact.*Spacious.*其他（自行填写）.*发送回答/su);
  assert.doesNotMatch(html, /<layout>|审批/u);
  const broken = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "turn.state", { ...completed, workbench_question: { ...question, options: [question.options[0], question.options[0]] } })));
  assert.equal(currentInteractiveQuestion(broken), undefined);
  assert.equal(broken.cursor, 1);
});

test("a command receipt never becomes transcript text, and ordered message parts and tool updates render once", () => {
  const first = page(0,
    event(1, "turn.command", receipt),
    event(2, "message", { ...turn, message_id: id(7), role: "user", text: "question", part_index: 0, complete: true }),
    event(3, "tool.state", { ...turn, effect_id: id(8), descriptor_ref: "tool:first", state: "running" }),
    event(4, "effect.state", { raw: "private evidence" }));
  const state = mergeInteractiveEvents(emptyInteractiveTranscript(), first);
  assert.equal(mergeInteractiveEvents(state, first), state);
  const next = mergeInteractiveEvents(state, page(4,
    event(5, "tool.state", { ...turn, effect_id: id(8), descriptor_ref: "tool:first", state: "completed" }),
    event(6, "tool.state", { ...turn, effect_id: id(9), descriptor_ref: "tool:second", state: "denied" }),
    event(7, "item.completed", { ...turn, item_id: id(10), item_type: "assistant_message", text: "<test>", part_index: 0, complete: false }),
    event(8, "item.completed", { ...turn, item_id: id(10), item_type: "assistant_message", text: " done", part_index: 1, complete: true }),
    event(9, "turn.state", { ...turn, state: "completed", final_item_id: id(10) })));
  assert.equal(next.rows.length, 4);
  const markup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: next.rows, turns: next.turns,
    rounds: interactiveCompletedRounds(next.rows, next.turns, next.receipts) }));
  assert.equal(markup.match(/question/gu)?.length, 1);
  assert.equal(markup.match(/tool:first/gu)?.length, 1);
  assert.match(markup, /<details/u);
  assert.match(markup, /&lt;test&gt; done/u);
  assert.doesNotMatch(markup, /private evidence|<test>/u);
});

test("steer status only matches a complete exact user item before the exact turn ends", () => {
  const steer = { ...turn, request_id: id(100), request_sha256: hash(100), action: "steer", disposition: "queued", text: "correct goal" };
  const sameItem = { ...turn, item_id: steer.request_id, item_type: "user_message" };
  const terminal = { ...turn, state: "interrupted" };
  const accepted = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "turn.command", steer)));
  const status = (current: typeof accepted) => current.rows.find((row) => row.kind === "steer")?.status;
  assert.equal(status(accepted), "accepted");
  const wrongEpoch = mergeInteractiveEvents(accepted, page(1,
    event(2, "item.completed", { ...sameItem, turn_epoch: id(999), text: steer.text }),
    event(3, "turn.state", { ...terminal, turn_epoch: id(999) })));
  assert.equal(status(wrongEpoch), "accepted");

  const half = mergeInteractiveEvents(accepted, page(1,
    event(2, "item.started", sameItem), event(3, "item.completed", { ...sameItem, part_index: 0, complete: false, text: "correct " })));
  assert.equal(status(half), "accepted");
  const included = mergeInteractiveEvents(half, page(3, event(4, "item.completed", { ...sameItem, part_index: 1, complete: true, text: "goal" }),
    event(5, "turn.state", terminal)));
  assert.equal(status(included), "included");
  const includedMarkup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: included.rows, onRetrieveSteer: () => {} }));
  assert.match(includedMarkup, /插话已记入本轮记录/u);
  assert.doesNotMatch(includedMarkup, /模型已收到/u);
  assert.equal(includedMarkup.match(/correct goal/gu)?.length, 1);
  assert.doesNotMatch(includedMarkup, /取回到草稿/u);

  const stopped = mergeInteractiveEvents(half, page(3, event(4, "turn.state", terminal)));
  assert.equal(status(stopped), "not_included");
  const render = (steerCoverage: boolean) => renderToStaticMarkup(createElement(InteractiveMessages, {
    rows: stopped.rows, steerCoverage, onRetrieveSteer: () => {} }));
  assert.match(render(true), /取回到草稿/u);
  assert.match(render(false), /插话纳入状态未确认/u);
  assert.doesNotMatch(render(false), /取回到草稿/u);
  assert.throws(() => mergeInteractiveEvents(accepted, page(2, event(3, "turn.state", terminal))), /event_gap/u);
  const late = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "turn.state", terminal),
    event(2, "turn.command", steer)));
  assert.equal(status(late), "unknown");
  const duplicate = mergeInteractiveEvents(stopped, page(4, event(5, "turn.command", steer)));
  assert.equal(duplicate.rows.length, stopped.rows.length);
  assert.equal(status(duplicate), "not_included");
});

test("a corrupt cursor, message gap, or mismatched approval never advances the projection", () => {
  const pending = { approval_id: id(11), action_sha256: hash(12), permission_revision: hash(13),
    action: "tool", ref: "tool:test", mode: "user_approval", expires_at_unix_ms: 99_999_999_999, preview: { operation: "read" } };
  const projected = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", pending)));
  assert.throws(() => page(1, event(3, "turn.command", receipt)));
  assert.throws(() => mergeInteractiveEvents(projected, page(1, event(2, "message", {
    ...turn, message_id: id(14), role: "assistant", text: "late", part_index: 1, complete: true,
  }))), /message_gap/u);
  assert.throws(() => mergeInteractiveEvents(projected, page(1, event(2, "approval.resolved", {
    ...pending, action_sha256: hash(99), status: "approved",
  }))), /approval_conflict/u);
  const resolved = mergeInteractiveEvents(projected, page(1, event(2, "approval.resolved", { ...pending, status: "denied" })));
  assert.equal(resolved.approvals.size, 0);
  assert.equal(mergeInteractiveEvents(projected, page(1, event(2, "approval.resolved", { ...pending, status: "expired" }))).approvals.size, 0);
  assert.equal(projected.cursor, 1);
  assert.equal(projected.approvals.size, 1);
});

test("directory and policy operations stay on the framework namespace; no Task fallback", async () => {
  const calls: unknown[] = [];
  const current = { project_id: scope.project_id, logical_project: false, owner_epoch: 1, permission_mode: "custom",
    title: "session", revision: 2, state: "open", created_at_unix_ms: 1, updated_at_unix_ms: 2,
    session: { authority: "workbench", source_workspace_id: "workspace", conversation_id: scope.conversation_id },
    target: { kind: "workbench" }, capabilities: { send: true, rename: true, close: true } };
  const runtime = createInteractiveConversationRuntime(async (native, protocol, request) => {
    calls.push({ native, protocol, request });
    if (protocol.endsWith(".list")) return { sessions: [current], next_cursor: null };
    return { mutation_id: id(20), session: current };
  });
  const request = { ...scope, mutation_id: id(20), expected_revision: 1, expected_owner_epoch: 1, permission_mode: "custom" as const };
  assert.equal((await runtime.mutateSession({ action: "policy.update", request })).permission_mode, "custom");
  await assert.rejects(runtime.listSessions(null, id(99)));
  assert.deepEqual(calls[0], { native: "conversation_framework_session_policy_update", protocol: "conversation.framework.session.policy.update", request });
  assert.deepEqual(calls[1], { native: "conversation_framework_session_list", protocol: "conversation.framework.session.list", request: { project_id: id(99), cursor: null } });
});

test("an unknown write is kept separate from definitive preflight rejection", () => {
  assert.equal(interactiveMutationUnconfirmed(new Error("network closed")), true);
  assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("llm.interactive.result_unknown", "")), true);
  assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("llm.interactive.turn_stale", "")), false);
  assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("llm.interactive.queue_entry_interrupted", "")), false);
  assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("llm.interactive.turn_compacting", "")), false);
  assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("llm.interactive.outcome_unknown", "")), false);
  assert.equal(interactiveMutationUnconfirmed(new DesktopRuntimeError("conversation.framework.plugin_catalog_unavailable", "")), false);
});

test("only native approval lifecycle refusals close a late decision locally", () => {
  for (const status of ["expired", "invalidated", "stopped"] as const) {
    assert.equal(interactiveApprovalClosure(new DesktopRuntimeError(`conversation.framework.approval_${status}`, "")), status);
  }
  for (const code of ["conversation.framework.approval_denied", "conversation.framework.approval_result_unknown", "llm.interactive.approval_stopped"]) {
    assert.equal(interactiveApprovalClosure(new DesktopRuntimeError(code, "")), null);
  }
  assert.equal(interactiveApprovalClosure(new Error("conversation.framework.approval_expired")), null);
});

test("agent reads stay scoped and event requests pass only the supplied wait and live revision", async () => {
  const calls: unknown[] = [];
  const runtime = createInteractiveConversationRuntime(async (native, protocol, request) => {
    calls.push({ native, protocol, request });
    if (protocol.endsWith(".agent.view")) return { self: { agent_uid: id(51), display_name: "山青", role: "research", state: "running", turn_id: turn.turn_id, subject_id: "hidden" },
      manager_uid: null, children: [{ agent_uid: id(52), display_name: "星池", role: "execution", state: "unknown", turn_id: null }],
      active_peers: [], remaining: 0, next_cursor: null };
    return { events: [], next_sequence: 10, has_more: false, tail_incomplete: false, retry_after_ms: 250 };
  });
  const result = await runtime.readAgents(scope);
  assert.equal(result.self.agent_uid, id(51));
  assert.equal(result.self.display_name, "山青");
  assert.deepEqual(result.children[0], { agent_uid: id(52), display_name: "星池", role: "execution", state: "unknown", turn_id: null });
  assert.equal("subject_id" in result.self, false);
  assert.equal((await runtime.readEvents(scope, 10, 50, 1_000)).retryAfterMs, 250);
  await runtime.readEvents(scope, 10, 50, 0, 3);
  assert.deepEqual(calls[0], { native: "conversation_framework_agent_view", protocol: "conversation.framework.agent.view", request: { ...scope, cursor: null } });
  assert.deepEqual(calls[1], { native: "llm_interactive_events_read", protocol: "llm.interactive.events.read", request: { ...scope, after_sequence: 10, limit: 50, wait_ms: 1_000 } });
  assert.deepEqual(calls[2], { native: "llm_interactive_events_read", protocol: "llm.interactive.events.read",
    request: { ...scope, after_sequence: 10, limit: 50, after_live_revision: 3 } });
});

test("manual compaction has its own scoped write and original receipt read, without message fields", async () => {
  const request = { ...scope, request_id: id(30), model_option_ref: "model:example" };
  const accepted = { ...turn, request_id: request.request_id, action: "context.compact", disposition: "accepted",
    request_sha256: hash(44), model_option_ref: request.model_option_ref };
  const calls: unknown[] = [];
  const runtime = createInteractiveConversationRuntime(async (native, protocol, body) => {
    calls.push({ native, protocol, body });
    return protocol.endsWith(".receipt") ? { receipt: accepted } : accepted;
  });
  assert.deepEqual(await runtime.turn({ action: "context.compact", request }), accepted);
  assert.deepEqual(await runtime.readCompactionReceipt?.(scope, request.request_id), accepted);
  assert.deepEqual(calls, [
    { native: "llm_interactive_context_compact", protocol: "llm.interactive.context.compact", body: request },
    { native: "llm_interactive_context_receipt", protocol: "llm.interactive.context.receipt", body: { ...scope, request_id: request.request_id } },
  ]);
  assert.throws(() => checkedInteractiveReceipt({ action: "context.compact", request }, { ...accepted, text: "not a message" }));
  const projected = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "turn.command", accepted)));
  assert.equal(projected.rows.length, 0);
});

test("context window null stays unknown, and compaction updates its own lifecycle without replacing messages", () => {
  const context = { ...turn, window_tokens: null, input_limit_tokens: 13_516, output_reserve_tokens: 2_048,
    soft_limit_tokens: 12_164, input_tokens: null, media_tokens: null, source: "media_unverified", window_source: "unknown" };
  const original = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "message", { ...turn, message_id: id(7), role: "user", text: "keep original", part_index: 0, complete: true }),
    event(2, "compaction.state", { ...turn, state: "started", before_tokens: 12000 }),
    event(3, "rollout.compacted", {}),
    event(4, "compaction.state", { ...turn, state: "completed", before_tokens: 12000, after_tokens: 5100, checkpoint_id: id(20) }),
    event(5, "context.state", context)));
  assert.equal(original.context?.window_tokens, null);
  assert.equal(original.rows.length, 2);
  const markup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: original.rows }));
  assert.match(markup, /keep original/u);
  assert.match(markup, /上下文已压缩/u);
  assert.match(markup, /整包输入估算 12,000 → 5,100 tokens（本步整包保留约 42\.5%）/u);
  const incomplete = mergeInteractiveEvents(original, page(5, event(6, "context.state", { ...context, input_tokens: 0 })));
  assert.equal(incomplete.inspectorIncomplete, true);
  assert.equal(incomplete.context, original.context);
  assert.equal(incomplete.rows, original.rows);
});

test("a provider-neutral context estimate cannot block assistant and terminal events", () => {
  const context = { ...turn, window_tokens: null, input_limit_tokens: 13_516, output_reserve_tokens: 2_048,
    soft_limit_tokens: 12_164, input_tokens: 271, media_tokens: 0, source: "compatibility_estimate", window_source: "unknown" };
  const result = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "message", { ...turn, message_id: id(7), role: "user", text: "keep message", part_index: 0, complete: true }),
    event(2, "context.state", context),
    event(3, "message", { ...turn, message_id: id(8), role: "assistant", text: "confirmed reply", part_index: 0, complete: true }),
    event(4, "turn.state", { ...turn, state: "completed" })));
  assert.equal(result.context?.window_tokens, null);
  assert.equal(result.context?.input_tokens, 271);
  const markup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: result.rows }));
  assert.match(markup, /keep message.*confirmed reply/u);
  const incomplete = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "context.state", { ...context, media_tokens: 272 }),
    event(2, "message", { ...turn, message_id: id(8), role: "assistant", text: "confirmed reply", part_index: 0, complete: true }),
    event(3, "turn.state", { ...turn, state: "completed" })));
  assert.equal(incomplete.inspectorIncomplete, true);
  assert.equal(incomplete.context, undefined);
  assert.equal(incomplete.cursor, 3);
  assert.equal([...incomplete.turns.values()][0]?.state, "completed");
  assert.match(renderToStaticMarkup(createElement(InteractiveMessages, { rows: incomplete.rows })), /confirmed reply/u);
});

test("automatic review escalation reuses the exact approval instead of showing a second one", () => {
  const approval = { approval_id: id(41), action_sha256: hash(42), permission_revision: hash(43), action: "tool",
    ref: "tool:test", mode: "auto_review", expires_at_unix_ms: Date.now() + 10_000, preview: {} };
  const first = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", approval)));
  const escalated = { ...approval, mode: "user_approval", reason_code: "review_unavailable",
    expires_at_unix_ms: Date.now() + 30 * 60_000 };
  const next = mergeInteractiveEvents(first, page(1, event(2, "approval.requested", {
    ...escalated, review_failure_reason: "deadline_outcome_unknown",
  })));
  assert.equal(next.approvals.size, 1);
  assert.equal(next.approvals.get(approval.approval_id)?.reason_code, "review_unavailable");
  assert.equal(next.approvals.get(approval.approval_id)?.review_failure_reason, "deadline_outcome_unknown");
  assert.equal(next.approvals.get(approval.approval_id)?.expires_at_unix_ms, escalated.expires_at_unix_ms);
  assert.equal(next.rows.length, first.rows.length);
  const pending = next.rows.at(-1);
  assert(pending?.kind === "approval");
  const render = (row: typeof pending) => renderToStaticMarkup(createElement(InteractiveApprovalCard, { row, allowed: true, onDecision() {} }));
  assert.match(render(pending), /自动审查已超时，原模型请求结果未确认.*人工审批最多等待 30 分钟/u);
  const reviewing = first.rows.at(-1);
  assert(reviewing?.kind === "approval");
  assert.doesNotMatch(render(reviewing), /30 分钟|请在.*前决定|<button/u);
  const done = mergeInteractiveEvents(next, page(2, event(3, "approval.resolved", { ...approval, status: "denied" }))).rows.at(-1);
  assert(done?.kind === "approval");
  assert.match(render(done), /已拒绝.*原模型请求结果未确认.*操作详情/u);
  for (const changed of [{ ...approval, expires_at_unix_ms: escalated.expires_at_unix_ms },
    { ...escalated, action_sha256: hash(99) }, { ...escalated, permission_revision: hash(99) },
    { ...escalated, reason_code: undefined }]) {
    assert.throws(() => mergeInteractiveEvents(first, page(1, event(2, "approval.requested", changed))), /approval_conflict/u);
  }
  assert.throws(() => mergeInteractiveEvents(next, page(2, event(3, "approval.requested",
    { ...escalated, expires_at_unix_ms: escalated.expires_at_unix_ms + 1 }))), /approval_conflict/u);

  const invalid = mergeInteractiveEvents(first, page(1, event(2, "approval.requested", {
    ...escalated, review_failure_reason: "private raw provider error", review_decoder_reason: "proof_mismatch",
  }))).rows.at(-1);
  assert(invalid?.kind === "approval");
  assert.match(render(invalid), /审批模型的回执与本次操作不匹配/u);
  assert.doesNotMatch(render(invalid), /private raw provider error/u);
  const supplier = mergeInteractiveEvents(first, page(1, event(2, "approval.requested", {
    ...escalated, review_failure_reason: "provider_failed", review_http_status: 429,
    review_provider_code: "llm.provider_request_failed", review_message: "private supplier response",
  }))).rows.at(-1);
  assert(supplier?.kind === "approval");
  assert.match(render(supplier), /供应商返回错误.*操作详情.*http_status.*429.*llm\.provider_request_failed/su);
  assert.doesNotMatch(render(supplier), /private supplier response/u);
});

test("exact turn termination closes a stale approval on stream and replay without activating the queue", () => {
  const asked = { ...turn, approval_id: id(50), action_sha256: hash(51), permission_revision: hash(52),
    action: "tool", ref: "tool:fixture", mode: "user_approval", expires_at_unix_ms: Date.now() + 30 * 60_000, preview: {} };
  const following = { turn_id: id(53), turn_epoch: id(54) };
  const queue = { revision: 1, paused: true, entries: [{ ...following, entry_id: id(55), text: "queued follow-up",
    model_option_ref: null, attachment_ids: [] }] };
  const request = event(1, "approval.requested", asked);
  const running = event(2, "turn.state", { ...turn, state: "waiting_approval" });
  const waiting = event(3, "queue.state", queue);
  const wrongEpoch = event(4, "turn.state", { ...turn, turn_epoch: id(56), state: "interrupted" });
  const terminal = event(5, "turn.state", { ...turn, state: "interrupted" });
  const stopped = event(6, "approval.resolved", { ...asked, status: "invalidated", reason_code: "approval_stopped" });
  const initial = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, request, running, waiting, wrongEpoch));
  assert.equal(initial.approvals.size, 1);
  assert.equal(hasInteractiveWork(initial), true);
  const finished = mergeInteractiveEvents(initial, page(4, terminal));
  const render = (transcript: typeof finished) => {
    const row = transcript.rows.find((candidate) => candidate.kind === "approval");
    assert(row);
    return renderToStaticMarkup(createElement(InteractiveApprovalCard, { row, allowed: true, onDecision() {} }));
  };
  assert.equal(finished.approvals.size, 0);
  assert.deepEqual(finished.queue, queue);
  assert.equal(hasInteractiveWork(finished), false);
  assert.match(render(finished), /轮次已结束/u);
  assert.doesNotMatch(render(finished), /待审批|<button/u);
  const confirmed = mergeInteractiveEvents(finished, page(5, stopped));
  const reloaded = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, request, running, waiting, wrongEpoch, terminal, stopped));
  assert.equal(render(reloaded), render(confirmed));
  assert.match(render(confirmed), /轮次已停止/u);
  assert.equal(reloaded.approvals.size, 0);
  assert.deepEqual(reloaded.queue, queue);

  const resumed = mergeInteractiveEvents(reloaded, page(6,
    event(7, "queue.state", { revision: 2, paused: false, entries: [], activated: following })));
  assert.deepEqual(resumed.queue, { revision: 2, paused: false, entries: [] });
  assert.equal(hasInteractiveWork(resumed), true);
  assert.equal(resumed.approvals.size, 0);
});

test("approval defaults to Chinese independently of prompt language and settles in the same transcript position", () => {
  const other = { turn_id: id(80), turn_epoch: id(81) };
  const asked = { ...turn, approval_id: id(82), action_sha256: hash(83), permission_revision: hash(84),
    action: "tool", ref: "workbench.fixture.command", mode: "user_approval", expires_at_unix_ms: Date.now() + 10_000,
    preview: { operation: "run_sandboxed_command", access: "read", command: "Get-ChildItem", network: "codex_profile_disabled",
      working_directory: "I:\\private\\资料" } };
  const user = (target: typeof turn, item: number, text: string) =>
    ({ ...target, item_id: id(item), item_type: "user_message", text, part_index: 0, complete: true });
  const opened = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "item.completed", user(turn, 85, "Please check the files.")),
    event(2, "item.completed", user(other, 86, "请查看目录")),
    event(3, "approval.requested", asked)));
  const at = opened.rows.at(-1);
  assert(at?.kind === "approval");
  const render = (row: typeof at, language?: "en") => renderToStaticMarkup(createElement(InteractiveApprovalCard,
    { row, allowed: true, onDecision() {}, ...(language === undefined ? {} : { language }) }));
  const markup = render(at);
  const firstScreen = markup.split("<details")[0] ?? "";
  assert.match(firstScreen, /lang="zh".*操作审批.*待审批.*只读命令.*运行位置：<bdi>资料<\/bdi>.*不会修改项目文件。不会联网。.*只允许这一次操作/su);
  assert.doesNotMatch(firstScreen, /Get-ChildItem|private/u);
  assert.match(firstScreen, /模型未说明为何需要这项操作/u);
  assert.match(markup, /操作详情.*Get-ChildItem.*批准<\/button>.*拒绝<\/button>.*拒绝理由（可选）/su);
  assert.doesNotMatch(markup, /Operation approval|Awaiting approval|Operation details/u);
  assert.match(render(at, "en"), /lang="en".*Operation approval.*Awaiting approval.*read-only command.*Approve<\/button>.*Deny<\/button>.*Reason for denying/su);
  assert.doesNotMatch(markup, /<details[^>]*\sopen/u);
  const done = mergeInteractiveEvents(opened, page(3, event(4, "approval.resolved", { ...asked, status: "approved" }),
    event(5, "approval.resolved", { ...asked, status: "consumed" })));
  const receiptRow = done.rows.at(-1);
  assert(receiptRow?.kind === "approval");
  assert.equal(receiptRow.key, at.key);
  assert.equal(done.approvals.size, 0);
  const receiptMarkup = render(receiptRow);
  assert.match(receiptMarkup, /data-settled="true" data-consumed="true".*<summary><span role="status">已允许这次操作<\/span><\/summary>/u);
  assert.doesNotMatch(receiptMarkup, /批准已使用|<button|<details[^>]*\sopen/u);
  assert.match(render(receiptRow, "en"), /data-settled="true".*Allowed this operation/u);
});

function directoryApprovalFixture(access: "read" | "write") {
  return { ...turn, approval_id: id(185), action_sha256: hash(186), permission_revision: hash(187),
    action: "tool", ref: "workbench.common.conversation-engineering.request-directory.v1", mode: "user_approval",
    expires_at_unix_ms: Date.now() + 30 * 60_000, preview: { operation: "request_directory", access,
      target: "I:\\private-parent\\资料", scope: "this_conversation_only", reason: "fixture directory request" } };
}

function renderDirectoryApproval(view: ReturnType<typeof emptyInteractiveTranscript>, language: ApprovalDisplayLanguage,
  pending?: InteractiveApprovalDecisionState) {
  const row = view.rows.at(-1);
  assert(row?.kind === "approval");
  return renderToStaticMarkup(createElement(InteractiveApprovalCard, { row, language, pending, allowed: true, onDecision() {} }));
}

test("exact directory approval shows the native confirmation step without exposing the full path outside details", () => {
  for (const language of ["zh", "en"] as const) {
    for (const access of ["read", "write"] as const) {
      const asked = directoryApprovalFixture(access);
      const opened = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
        event(1, "approval.requested", asked)));
      const markup = renderDirectoryApproval(opened, language);
      const [main = "", tail = ""] = markup.split("<details", 2);
      const [details = "", actions = ""] = tail.split("</details>", 2);
      if (language === "zh") {
        assert.match(main, /目录访问审批.*待审批.*文件夹：<bdi>资料<\/bdi>.*本请求不读取或修改文件内容。授权仅限此会话，可撤销。/u);
        assert.match(main, access === "read" ? /只读权限/u : /读写权限/u);
        assert.match(main, /系统目录选择框，并定位到此文件夹。请确认同一文件夹；取消不会授予本次权限。/u);
        assert.match(details, /<summary>操作详情<\/summary>/u);
        assert.match(main, /模型说明：.*fixture directory request/u);
        assert.match(actions, /批准<\/button>.*拒绝<\/button>.*拒绝理由（可选）/u);
      } else {
        assert.match(main, /Folder access approval.*Awaiting approval.*Folder: <bdi>资料<\/bdi>.*This request does not read or change file contents\. Access is limited to this conversation and can be revoked\./u);
        assert.match(main, access === "read" ? /read-only/u : /read and write access/u);
        assert.match(main, /system folder picker at this folder\. Confirm the same folder; canceling does not grant this access\./u);
        assert.match(details, /<summary>Operation details<\/summary>/u);
        assert.match(main, /Model explanation: .*fixture directory request/u);
        assert.match(actions, /Approve<\/button>.*Deny<\/button>.*Reason for denying \(optional\)/u);
      }
      const descriptionIds = actions.match(/interactive-approval__accept" aria-describedby="([^"]+)"/u)?.[1]?.split(" ");
      assert.equal(descriptionIds?.length, 3);
      assert(descriptionIds?.every((id) => main.includes(`<p id="${id}">`)));
      assert.doesNotMatch(main + actions, /private-parent|只允许这一次操作|Permission is for this operation only|disabled=""/u);
      assert.doesNotMatch(details, /^[^>]*\sopen/u);
      assert.match(details, /fixture directory request/u);
      assert(details.includes(JSON.stringify(asked.preview.target).slice(1, -1)));
    }
  }
});

test("directory approval states do not claim the picker ran or the folder was granted", () => {
  const asked = directoryApprovalFixture("read");
  const opened = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", asked)));
  const submitting = renderDirectoryApproval(opened, "zh", "submitting");
  assert.match(submitting, /正在提交审批决定/u);
  assert.match(submitting, /interactive-approval__accept" disabled=""/u);
  const unknown = renderDirectoryApproval(opened, "en", "unknown");
  assert.match(unknown, /Approval receipt unconfirmed.*interactive-approval__accept" disabled=""/su);
  assert.doesNotMatch(unknown, /interactive-approval__accept"[^>]*aria-describedby=|Approving opens|picker was approved/u);

  const approved = mergeInteractiveEvents(opened, page(1, event(2, "approval.resolved", { ...asked, status: "approved" })));
  const consumed = mergeInteractiveEvents(approved, page(2, event(3, "approval.resolved", { ...asked, status: "consumed" })));
  const denied = mergeInteractiveEvents(opened, page(1, event(2, "approval.resolved", { ...asked, status: "denied" })));
  const zhApproved = renderDirectoryApproval(approved, "zh");
  assert.equal(zhApproved, renderDirectoryApproval(opened, "zh", "approved"));
  assert.match(zhApproved, /已批准打开选择框（不代表目录已授权）/u);
  assert.match(renderDirectoryApproval(approved, "en"), /Opening the picker was approved; this is not a folder grant/u);
  assert.match(renderDirectoryApproval(consumed, "zh"), /<summary><span role="status">目录审批已使用（不代表目录已授权）<\/span><\/summary>/u);
  assert.match(renderDirectoryApproval(consumed, "en"), /Folder approval used; this does not confirm folder access/u);
  assert.match(renderDirectoryApproval(denied, "zh"), /已拒绝/u);
  for (const view of [approved, consumed, denied]) {
    assert.doesNotMatch(renderDirectoryApproval(view, "zh"), /<button|批准后会打开|已允许这次操作/u);
  }
});

test("only an explicit Beichen decision labels an approval, and consumption preserves that decision", () => {
  const asked = directoryApprovalFixture("read");
  const opened = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", asked)));
  const provenance = { decision_source: "beichen", _beichen_operation_id: id(193) };
  const approvalPage = page(1, event(2, "approval.resolved", { ...asked, ...provenance, status: "approved" }));
  const frame = approvalPage.events[0];
  assert(frame?.kind === "approval.resolved");
  assert.equal(frame.payload.decision_source, "beichen");
  assert.equal(Object.hasOwn(frame.payload, "_beichen_operation_id"), false);
  const approved = mergeInteractiveEvents(opened, approvalPage);
  const consumed = mergeInteractiveEvents(approved, page(2, event(3, "approval.resolved", { ...asked, status: "consumed" })));
  const denied = mergeInteractiveEvents(opened, page(1, event(2, "approval.resolved", { ...asked, ...provenance, status: "denied" })));
  const unlabeledConsumption = mergeInteractiveEvents(opened,
    page(1, event(2, "approval.resolved", { ...asked, ...provenance, status: "consumed" })));
  assert.match(renderDirectoryApproval(approved, "zh"), /北辰批准打开选择框（不代表目录已授权）/u);
  assert.match(renderDirectoryApproval(consumed, "zh"), /北辰批准 · 目录审批已使用（不代表目录已授权）/u);
  assert.match(renderDirectoryApproval(denied, "en"), /Denied by Beichen/u);
  assert.doesNotMatch(renderDirectoryApproval(unlabeledConsumption, "zh"), /北辰/u);
  for (const view of [approved, consumed, denied]) {
    assert.doesNotMatch(renderDirectoryApproval(view, "zh"), /<button|_beichen_operation_id/u);
  }
});

test("an unrelated approval with a directory operation tag does not get native picker copy", () => {
  const asked = { ...directoryApprovalFixture("write"), ref: "tool:other" };
  const view = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", asked)));
  const markup = renderDirectoryApproval(view, "en");
  assert.match(markup, /Operation approval.*Operation details.*Approve<\/button>.*Deny<\/button>/su);
  assert.doesNotMatch(markup, /Folder access approval|folder picker|interactive-approval__accept"[^>]*aria-describedby=/u);
});

test("a sidebar click is not public reading, and only a closed click permits an explicit queue restart", () => {
  const asked = { ...directoryApprovalFixture("read"), ref: "tool:fixture",
    preview: { operation: "browser_service.act", browser_scope: "conversation_sidebar", action: "click",
      element_ref: "el-42", page_ref: "browser-page-example" } };
  const view = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", asked)));
  const before = renderDirectoryApproval(view, "zh").split("<details")[0] ?? "";
  assert.match(before, /点击一次网页元素.*本对话的浏览器侧栏.*提交数据.*不代表执行成功/su);
  assert.doesNotMatch(before, /el-42|执行一次工具操作|搜索与公开网页审批/u);
  const after = mergeInteractiveEvents(view, page(1, event(2, "turn.state", {
    ...turn, state: "unknown", code: "llm.interactive.browser_click_outcome_unknown",
  })));
  const terminal = [...after.turns.values()].at(-1);
  assert(terminal);
  assert.equal(hasInteractiveWork(after), false);
  assert.match(interactiveTurnStatus(terminal), /未重复点击.*手动继续队列/u);
  assert.equal(interactiveTurnStatus({ ...terminal, code:"llm.interactive.outcome_unknown" }), "结果未确认");
});

test("chart approval describes submit in the display language and keeps the exact arguments collapsed", () => {
  const asked = { ...turn, approval_id: id(182), action_sha256: hash(183), permission_revision: hash(184),
    action: "tool", ref: "tool:fixture", mode: "user_approval", expires_at_unix_ms: Date.now() + 10_000,
    preview: { operation: "beichen.data_chart.design", chart_stage: "submit", chart_session: "qa_03", external_effect: "owned_chart" } };
  const row = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", asked))).rows.at(-1);
  assert(row?.kind === "approval");
  const render = (language: "zh" | "en") => renderToStaticMarkup(createElement(InteractiveApprovalCard,
    { row, allowed: true, pending: "unknown", onDecision() {}, language }));
  assert.match(render("zh"), /决定未确认.*制图操作.*对象：<bdi>提交生成图表<\/bdi>.*操作详情.*制图会话：<code>qa_03<\/code>.*<pre>.*owned_chart/su);
  assert.match(render("zh"), /<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*批准<\/button>.*<button[^>]*disabled=""[^>]*>(?:(?!<\/button>).)*拒绝<\/button>/su);
  assert.match(render("zh"), /<input(?=[^>]*aria-label="拒绝理由（可选）")(?=[^>]*\bdisabled="")[^>]*>/u);
  assert.match(render("en"), /Decision unconfirmed.*chart design operation.*Target: <bdi>Submit chart generation<\/bdi>.*Operation details.*Chart session: <code>qa_03<\/code>/su);
});

test("approval distinguishes model explanation from owner facts and leaves redacted views inert", () => {
  const request = { ...directoryApprovalFixture("read"), ref: "tool:fixture", approval_id: id(189) };
  for (const preview of [
    { operation: "read_text", target: "I:\\private\\sample.txt", reason: "not an explanation" },
    { operation: "write_text", target: "report.txt", backs_up_existing_file: true },
    { operation: "external_mcp_call", target: "https://example.invalid/path", transport: "streamable_http", tool: "publish" },
  ]) {
    const projected = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", {
      ...request, preview: { ...preview, model_explanation: "For a current <draft>, use this operation without promising a result." },
    })));
    const markup = renderDirectoryApproval(projected, "en");
    const summary = markup.split("<details")[0] ?? "";
    assert.match(summary, /Operation: .*Impact: .*Model explanation: .*current &lt;draft&gt;/su);
    assert.doesNotMatch(summary, /private|not an explanation|example\.invalid\/path|<draft>/u);
  }
  const projected = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "approval.requested", { ...request, preview: {} })));
  assert.doesNotMatch(renderDirectoryApproval(projected, "en"), /<button|Reason for denying|Model explanation/u);
});

test("approval feedback still returns an approval; executor purpose and review reason stay separate", async () => {
  const asked = { ...directoryApprovalFixture("read"), ref: "workbench.common.conversation-control-history.v1",
    reason_code: "review_escalated", reviewer_reason: "The cited <scope> could include another conversation.",
    preview: { operation: "history", source_project_id: scope.project_id, conversation_id: id(722),
      model_explanation: "Compare the prior outline." } };
  const opened = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0, event(1, "approval.requested", asked)));
  const html = renderDirectoryApproval(opened, "zh");
  assert.match(html, /读取指定对话的消息。.*模型说明：.*Compare the prior outline\..*审批模型意见：.*&lt;scope&gt;/su);
  assert.match(html, /批准<\/button>.*执行指示（可选）.*拒绝<\/button>.*拒绝理由（可选）/su);
  const identity = { approval_id: asked.approval_id, action_sha256: asked.action_sha256, permission_revision: asked.permission_revision };
  const result = { ...identity, status: "approved", feedback_pending: true };
  const operation = { ...scope, ...identity, decision: "approve" as const, approval_feedback: "Only the outline" };
  const runtime = createInteractiveConversationRuntime(async (_native, _protocol, request) => {
    assert.deepEqual(request, operation);
    return result;
  });
  assert.equal((await runtime.resolveApproval(operation)).status, "approved");
  const masked = mergeInteractiveEvents(opened, page(1, event(2, "approval.resolved", result)));
  assert.match(renderDirectoryApproval(masked, "zh"), /已批准并附执行指示/u);
  assert.doesNotMatch(renderDirectoryApproval(masked, "zh"), /已拒绝|<button/u);
  const done = mergeInteractiveEvents(masked, page(2, event(3, "approval.resolved", { ...identity, status: "consumed" })));
  assert.match(renderDirectoryApproval(done, "zh"), /已允许这次操作/u);
  assert.doesNotMatch(renderDirectoryApproval(done, "zh"), /已批准并附执行指示/u);
  const effect = { ...turn, effect_id: id(723), descriptor_ref: asked.ref };
  const work = mergeInteractiveEvents(done, page(3,
    event(4, "tool.state", { ...effect, state: "approval_feedback_pending" }),
    event(5, "item.completed", { ...turn, item_id: id(724), call_id: effect.effect_id, descriptor_ref: effect.descriptor_ref,
      item_type: "tool_result", status: "approval_feedback_pending" })));
  const tool = renderToStaticMarkup(createElement(InteractiveMessages, { rows: work.rows }));
  assert.match(tool, /已批准并附指示，原调用未执行/u);
  assert.doesNotMatch(tool, /未获批准|已拒绝/u);
});

test("consecutive reasoning and tools group without folding an agent action into the group", () => {
  const reasoning = { ...turn, item_type: "reasoning" };
  const tool = { ...turn, state: "completed" };
  const view = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "item.completed", { ...reasoning, item_id: id(90) }),
    event(2, "tool.state", { ...tool, descriptor_ref: "workbench.fixture.one", effect_id: id(91) }),
    event(3, "item.completed", { ...reasoning, item_id: id(92) }),
    event(4, "tool.state", { ...tool, descriptor_ref: "workbench.fixture.two", effect_id: id(93) }),
    event(5, "tool.state", { ...tool, descriptor_ref: "workbench.common.conversation-agent.v1", effect_id: id(94), child_agent_uid: id(94) }),
    event(6, "tool.state", { ...tool, descriptor_ref: "workbench.fixture.three", effect_id: id(95) })));
  const children = [{ agent_uid: id(94), role: "research", state: "running", turn_id: id(96), display_name: "项目审查" },
    { agent_uid: id(95), role: "execution", state: "idle", turn_id: null, display_name: "启动被拒" }] as const;
  const markup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: view.rows, agents: children }));
  assert.match(markup, /workbench\.fixture\.two.*项目审查.*运行中.*workbench\.fixture\.three/u);
  assert(!markup.includes("模型推理"));
  assert(!markup.includes("workbench.common.conversation-agent.v1"));
  assert(!markup.includes("启动被拒"));
});

test("trusted hard denial remains on the one tool row after the matching typed result", () => {
  const effect = { ...turn, effect_id: id(45), descriptor_ref: "workbench.common.conversation-engineering.write-text.v1" };
  const identity = { ...turn, call_id: effect.effect_id, item_id: id(46), descriptor_ref: effect.descriptor_ref };
  const approval = { approval_id: id(47), action_sha256: hash(48), permission_revision: hash(49), status: "denied", reason_code: "backup_required" };
  const result = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "approval.resolved", approval),
    event(2, "tool.state", { ...effect, state: "denied", reason_code: "backup_required" }),
    event(3, "item.completed", { ...identity, item_type: "tool_result", status: "denied" })));
  assert.equal(result.approvals.size, 0);
  assert.equal(result.rows.length, 1);
  const markup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: result.rows }));
  assert.equal(markup.match(/原文件超出当前可备份范围，未执行覆盖/gu)?.length, 1);
  assert.doesNotMatch(markup, /backup_required/u);

  const protectedPath = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
    event(1, "tool.state", { ...effect, state: "completed", effect_id: id(51) }),
    event(2, "tool.state", { ...effect, state: "denied", reason_code: "protected_path" })));
  const adjacentTools = renderToStaticMarkup(createElement(InteractiveMessages, { rows: protectedPath.rows }));
  assert.match(adjacentTools, /受保护路径，未执行/u);
  assert.doesNotMatch(adjacentTools, /<details[^>]*interactive-activity-group--round/u);
  assert.throws(() => page(0, event(1, "tool.state", { ...effect, state: "running", reason_code: "backup_required" })));
  assert.throws(() => page(0, event(1, "tool.state", { ...effect, state: "denied", reason_code: "untrusted message" })));
});

test("approval and policy denial details survive replay without trusting arbitrary reasons", () => {
  const effect = { ...turn, effect_id: id(71), descriptor_ref: "tool:example" };
  for (const [reason_code, label] of [
    ["approval_denied", "审批已拒绝，未执行"], ["approval_expired", "审批已到期，未执行"],
    ["approval_invalidated", "原审批已失效，未执行"], ["policy_denied", "当前权限或策略不允许，未执行"],
  ] as const) {
    const state = mergeInteractiveEvents(emptyInteractiveTranscript(), page(0,
      event(1, "tool.state", { ...effect, state: "denied", reason_code }),
      event(2, "item.completed", { ...turn, call_id: effect.effect_id, item_id: id(72),
        descriptor_ref: effect.descriptor_ref, item_type: "tool_result", status: "denied" })));
    assert.equal(state.rows.length, 1);
    const markup = renderToStaticMarkup(createElement(InteractiveMessages, { rows: state.rows }));
    assert.ok(markup.includes(label));
    assert.ok(!markup.includes(reason_code));
    assert.throws(() => page(0, event(1, "tool.state", { ...effect, state: "completed", reason_code })));
  }
});

test("interactive directory titles enforce the framework limit after trim", () => {
  assert.equal(validInteractiveTitle(` ${"名".repeat(128)} `), true);
  assert.equal(validInteractiveTitle("名".repeat(129)), false);
  assert.equal(validInteractiveTitle(" \n "), false);
  assert.equal(validInteractiveTitle("bad\0name"), false);
});

test("project directory selection is correlated and only its opaque grant reaches create", async () => {
  const calls: unknown[] = [];
  const request = { request_id: id(60) };
  const selection = { ...request, status: "selected", directory_selection_ref: id(61), display_path: "I:/test/allowed" };
  let pickerResponse: unknown = selection;
  const runtime = createInteractiveConversationRuntime(async (native, protocol, payload) => {
    calls.push({ native, protocol, payload });
    if (protocol.endsWith(".select")) return pickerResponse;
    return { mutation_id: id(62), project: {
      project_id: id(63), title: "bound", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1, has_directory: true,
      directory_display_path: selection.display_path, parent_project_id: null,
      capabilities: { create_project: true, create_session: true, rename: true, delete: true },
    } };
  });
  const approved = await runtime.selectProjectDirectory(request);
  assert.equal(approved.status, "selected");
  const command = { mutation_id: id(62), title: "bound", directory_selection_ref: approved.directory_selection_ref };
  assert.equal((await runtime.mutateProject({ action: "create", request: command })).directory_display_path, selection.display_path);
  assert.deepEqual(calls, [
    { native: "conversation_framework_project_directory_select", protocol: "conversation.framework.project.directory.select", payload: request },
    { native: "conversation_framework_project_create", protocol: "conversation.framework.project.create", payload: command },
  ]);
  assert.equal(JSON.stringify(calls).includes(selection.display_path), false);
  pickerResponse = { ...selection, request_id: id(64) };
  await assert.rejects(runtime.selectProjectDirectory(request));
  pickerResponse = { ...selection, status: "cancelled", directory_selection_ref: null, display_path: null };
  assert.equal((await runtime.selectProjectDirectory(request)).status, "cancelled");
});

test("project folder updates require an exact scoped projection and send only opaque references", async () => {
  const first = { grant_ref: id(73), display_path: "I:/fixture/first" };
  const second = { grant_ref: id(74), display_path: "I:/fixture/second" };
  const request = { project_id: id(71), mutation_id: id(72), expected_revision: 2,
    retain_grant_refs: [first.grant_ref], directory_selection_refs: [id(75)] };
  const project = {
    project_id: request.project_id, title: "Folder settings", revision: 3, created_at_unix_ms: 1, updated_at_unix_ms: 2,
    has_directory: true, directory_display_path: first.display_path, parent_project_id: null, directories: [first, second],
    capabilities: { create_project: true, create_session: true, rename: true, delete: true, set_directories: true },
  };
  let response = project;
  const calls: unknown[] = [];
  const runtime = createInteractiveConversationRuntime(async (native, protocol, payload) => {
    calls.push({ native, protocol, payload });
    return { mutation_id: request.mutation_id, project: response };
  });
  const command = { action: "directory.update", request } as const;
  assert.deepEqual((await runtime.mutateProject(command)).directories, [first, second]);
  assert.deepEqual(calls, [{ native: "conversation_framework_project_directory_update", protocol: "conversation.framework.project.directory.update", payload: request }]);
  assert.doesNotMatch(JSON.stringify(calls), /I:\//u);
  for (const invalid of [
    { ...project, project_id: id(76) }, { ...project, directories: [first, first] },
    { ...project, directories: [{ ...first, grant_ref: id(77) }, second] }, { ...project, directory_display_path: second.display_path },
  ]) {
    response = invalid;
    await assert.rejects(runtime.mutateProject(command));
  }
});

test("only the persisted successful sibling tool completion requests a directory refresh", () => {
  const tool = { ...turn, effect_id: id(21), descriptor_ref: "workbench.common.conversation-create-sibling.v1" };
  const rejected = page(0, event(1, "tool.state", { ...tool, state: "running" }),
    event(2, "tool.state", { ...tool, state: "denied" }),
    event(3, "tool.state", { ...tool, descriptor_ref: "workbench.common.chart.v1", state: "completed" }),
    event(4, "effect.state", { ...tool, state: "completed" }));
  assert.equal(siblingCreationSequence(rejected.events), 0);
  const completed = page(4, event(5, "tool.state", { ...tool, state: "completed" }));
  assert.equal(siblingCreationSequence(completed.events), 5);
});
