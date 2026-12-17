import assert from "node:assert/strict";
import { test } from "node:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { InteractiveApprovalCard, type ApprovalDisplayLanguage } from "../src/modules/conversation/interactive-approval-card.js";
import type { InteractiveApprovalDecisionState } from "../src/modules/conversation/interactive-session-state.js";
import { emptyInteractiveTranscript, mergeInteractiveEvents } from "../src/modules/conversation/interactive-transcript.js";
import { checkedInteractiveEventPage } from "../src/platform/interactive-conversation-runtime.js";

const tool = "workbench.common.conversation-agent.v1";
const agentUid = "d".repeat(32);
const receiverUid = "e".repeat(32);
const notePreview = {
  action: "spawn", role: "execution", text_excerpt: "Prepare an organized <DOCX> from the note images.",
  skill: { name: "笔记整理", package_id: "beichen.notes.organize", version: "1.1.0", content_pin: "b".repeat(64) },
};

function renderApproval(preview: Record<string, unknown>, { language = "zh", action = "tool", ref = tool, pending,
  reviewerReason, consumed = false }: Readonly<{ language?: ApprovalDisplayLanguage; action?: string; ref?: string;
  pending?: InteractiveApprovalDecisionState; reviewerReason?: string; consumed?: boolean }> = {}) {
  const identity = { approval_id: "a".repeat(32), action_sha256: "c".repeat(64), permission_revision: "d".repeat(64) };
  const event = (sequence: number, kind: string, payload: unknown) =>
    ({ version: 1, sequence, event_id: sequence.toString(16).padStart(32, "0"), kind, payload });
  const events = [event(1, "approval.requested", {
    ...identity, action, ref, mode: "user_approval", expires_at_unix_ms: Date.now() + 60_000, preview,
    ...(reviewerReason === undefined ? {} : { reason_code: "review_escalated", reviewer_reason: reviewerReason }),
  })];
  if (consumed) {
    events.push(event(2, "approval.resolved", { ...identity, status: "approved" }),
      event(3, "approval.resolved", { ...identity, status: "consumed" }));
  }
  const page = checkedInteractiveEventPage({ events, next_sequence: events.length, has_more: false, tail_incomplete: false }, 0, 50);
  const row = mergeInteractiveEvents(emptyInteractiveTranscript(), page).rows.at(-1);
  assert(row?.kind === "approval");
  const markup = renderToStaticMarkup(createElement(InteractiveApprovalCard, { row, language, pending, allowed: true, onDecision() {} }));
  const [main = "", folded = ""] = markup.split("<details", 2);
  const [details = "", controls = ""] = folded.split("</details>", 2);
  return { main, details, controls };
}

test("note Skill delegation shows the operation, target and model's task excerpt in both display languages", () => {
  const zh = renderApproval(notePreview);
  assert.match(zh.main, /智能体操作审批.*新建子智能体并交办任务。.*对象：<bdi>新建的执行子智能体，使用技能「笔记整理」<\/bdi>/u);
  assert.match(zh.main, /任务摘录（模型提供）：<\/strong><bdi>Prepare an organized &lt;DOCX&gt;.*模型给出的理由：<\/strong>预览未提供单独的理由。/u);
  assert.match(zh.main, /可能联网；批准不代表已执行或完成。.*预览未列工具.*预览不列附件；只有明确指定且已有权限的附件.*技能本身不授予权限。/u);
  assert.match(zh.controls, /批准<\/button>.*执行指示（可选）.*拒绝<\/button>.*拒绝理由（可选）/u);

  const en = renderApproval(notePreview, { language: "en" });
  assert.match(en.main, /Agent action approval.*Create a child agent and delegate a task.*Target: <bdi>New execution child agent using the skill &quot;笔记整理&quot;/u);
  assert.match(en.main, /Task excerpt \(from the model\): .*may use the network.*approval does not confirm execution or completion.*This preview does not list attachments/u);
  for (const { main, details } of [en, zh]) {
    assert.doesNotMatch(main, /<DOCX>|beichen\.notes\.organize|content_pin|will not use the network|不会联网/u);
    assert.doesNotMatch(details, /^[^>]*\sopen/u);
    assert.match(details, /workbench\.common\.conversation-agent\.v1.*content_pin/su);
  }
});

test("launch summaries distinguish explicit and incomplete tool scope from attachment scope and reasons", () => {
  const explicit = renderApproval({ ...notePreview, tool_refs: ["fixture.read", "fixture.write"],
    model_explanation: "Use the dedicated formatting guide.", reason: "Not the model's reason." },
  { language: "en", reviewerReason: "Check the granted tools." });
  assert.match(explicit.main, /Task excerpt.*2 tools requested for delegation \(see details\), subject to existing permissions.*attachments.*Model&#x27;s reason: <\/strong><bdi>Use the dedicated formatting guide\.<\/bdi>.*Reviewer&#x27;s reason: <\/strong><bdi>Check the granted tools\./u);
  assert.doesNotMatch(explicit.main, /fixture\.write|Not the model/u);
  assert.match(explicit.details, /fixture\.read.*fixture\.write/su);

  const attachmentOnly = renderApproval({ action: "continue", agent_uid: agentUid, text_excerpt: "", tool_refs: [] });
  assert.match(attachmentOnly.main, /任务摘录（模型提供）：<\/strong>预览未提供文字。.*未请求委派工具。预览不列附件/u);
  const unrecognized = renderApproval({ ...notePreview, tool_refs: "not a tool list" }, { language: "en" });
  assert.match(unrecognized.main, /The tool scope cannot be confirmed from this preview/u);
  assert.doesNotMatch(unrecognized.main, /default scope|No tools were requested/u);
});

test("only the exact tool approval and recognized owner action receive agent-specific copy", () => {
  const cases = [
    { preview: { ...notePreview, tool }, options: { ref: "workbench.common.conversation-agent.v2" } },
    { preview: notePreview, options: { action: "control" } },
    { preview: { ...notePreview, action: "unknown" } },
    { preview: { ...notePreview, operation: "read_text" } },
  ];
  for (const { preview, options } of cases) {
    const { main, details, controls } = renderApproval(preview, { language: "en", ...options });
    assert.match(main, /Operation approval.*Run a tool operation.*File changes and network use are unconfirmed/u);
    assert.doesNotMatch(main, /Create a child agent|Task excerpt|笔记整理|权限范围|Inspect local files/u);
    assert.match(details, /笔记整理/u);
    assert.match(controls, /Approve<\/button>.*Deny<\/button>/u);
  }
});

test("other native conversation-agent previews describe the actual effect without implying a completed action", () => {
  const cases = [
    [{ action: "continue", agent_uid: agentUid, text_excerpt: "Continue the outline." }, "给已有子智能体交办新任务", "Give a new task to an existing child agent", "可能联网"],
    [{ action: "send", agent_uid: agentUid, text_excerpt: "Keep the outline." }, "向智能体发送消息", "Send a message to an agent", "消息摘录"],
    [{ action: "close", agent_uid: agentUid }, "关闭子智能体及其下属", "Close a child agent and its descendants", "清理它们的历史记录和自有附件"],
    [{ action: "offer_transfer", agent_uid: agentUid, receiver_uid: receiverUid }, "邀请另一个智能体接管子智能体", "Invite another agent to take over a child agent", `接收方：智能体 ${receiverUid}`],
    [{ action: "accept_transfer", agent_uid: agentUid }, "接受邀请并接管子智能体", "Accept the offer and take over a child agent", "将成为其管理者"],
    [{ operation: "view_agents" }, "查看智能体的状态", "View agent status", "可能包含直属子智能体的回复摘录"],
    [{ operation: "validate_agent_request" }, "校验智能体请求", "Check the agent request", "只返回参数错误"],
  ] as const;
  for (const [preview, zhAction, enAction, zhImpact] of cases) {
    const zh = renderApproval(preview).main;
    const en = renderApproval(preview, { language: "en" }).main;
    assert(zh.includes(zhAction) && zh.includes(zhImpact), zhAction);
    assert(en.includes(enAction), enAction);
    if ("agent_uid" in preview) assert(zh.includes(`对象：<bdi>智能体 ${agentUid}`));
  }
});

test("an unconfirmed decision remains disabled and a consumed approval does not claim the child ran", () => {
  const unknown = renderApproval(notePreview, { language: "en", pending: "unknown" });
  assert.match(unknown.main, /Decision unconfirmed.*Task excerpt/u);
  assert.match(unknown.controls, /interactive-approval__accept" disabled="".*Approve<\/button>.*disabled="".*Deny<\/button>/u);
  const used = renderApproval(notePreview, { language: "en", consumed: true });
  assert.match(used.main, /data-consumed="true"/u);
  assert.match(used.details, /Allowed this operation.*Task excerpt/su);
  assert.doesNotMatch(used.main, /Task excerpt|started|completed/u);
  assert.doesNotMatch(used.controls, /<button/u);
});
