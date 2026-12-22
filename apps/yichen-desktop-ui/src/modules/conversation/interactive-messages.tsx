import { Check, ChevronRight, ChevronsDownUp, CircleAlert, CornerUpRight, Info, LoaderCircle, Puzzle, Undo2, User, Wrench } from "lucide-react";
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { ConversationContentBody } from "../../ai/conversation-content.js";
import { conversationMediaSlots } from "../../ai/conversation-markdown.js";
import { ConversationDeliveryCard } from "../../ai/conversation-delivery-card.js";
import { ComputerUsePreviews } from "../../ai/computer-use-previews.js";
import type { InteractiveTimingSegment } from "../../platform/interactive-timing.js";
import type { ConversationCitationProjection } from "../../ai/conversation-markdown.js";
import { ConversationFileTarget } from "../../ai/conversation-targets.js";
import type { InteractiveAttachment } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveContext } from "../../platform/interactive-context.js";
import type { InteractiveAgent, InteractiveDenialReason, InteractiveSequenceFailureSource, InteractiveToolState, InteractiveTurn, InteractiveTurnState } from "../../platform/interactive-conversation-runtime.js";
import { InteractiveAgentLine, interactiveAgentToolRef } from "./interactive-agents.js";
import { InteractiveMessageActions } from "./interactive-message-actions.js";
import type { InteractiveCompletedRound, InteractiveFinalRow } from "./interactive-rounds.js";
import { interactiveToolLabel } from "./interactive-tool-label.js";
import { interactiveTurnKey, isClosedUnconfirmedClick, isInteractiveReplyRepair, isInteractiveTurnActive, isInteractiveTurnIssue, type InteractiveApprovalRow, type InteractiveTranscriptRow } from "./interactive-transcript.js";

const toolLabels: Readonly<Record<InteractiveToolState | "proposed", string>> = {
  proposed: "待调度",
  waiting_approval: "等待审批", running: "执行中", completed: "已完成", failed: "失败", denied: "未获批准", unknown: "结果未确认",
  approval_feedback_pending: "已批准并附指示，原调用未执行",
};
const denialLabels: Readonly<Record<InteractiveDenialReason, string>> = {
  protected_path: "受保护路径，未执行",
  backup_required: "原文件超出当前可备份范围，未执行覆盖",
  approval_denied: "审批已拒绝，未执行",
  approval_expired: "审批已到期，未执行",
  approval_invalidated: "原审批已失效，未执行",
  policy_denied: "当前权限或策略不允许，未执行",
  plugin_policy_denied: "本轮选用的插件限制了此工具，未执行",
};
export const interactiveTurnLabels: Readonly<Record<InteractiveTurnState, string>> = {
  queued: "排队中", running: "运行中", waiting_model: "等待模型", waiting_tool: "等待工具", waiting_approval: "等待审批",
  cancelling: "正在停止", completed: "已完成", failed: "失败", interrupted: "已停止", unknown: "结果未确认",
};
const sequenceFailureLabels: Readonly<Record<InteractiveSequenceFailureSource, string>> = {
  skill_pin: "工作台无法确认本轮选定的技能仍可用，已停止本轮。",
  skill_offer: "工作台无法确认本轮已披露的技能目录仍然有效，已停止本轮。",
  mcp: "工作台无法确认本轮 MCP 工具目录仍然有效，已停止本轮。",
  browser: "工作台无法确认本轮浏览器工具仍可用，已停止本轮。",
  engineering: "工作台无法确认本轮工程工具仍可用，已停止本轮。",
  workbench_control: "本轮工作台控制工具未能通过复核，已停止本轮。",
};
export function interactiveTurnStatus(turn: InteractiveTurn, context?: InteractiveContext): string {
  if (isClosedUnconfirmedClick(turn)) return "本轮已结束。网页点击结果未确认，未重复点击。可发送新消息，或手动继续队列。";
  if (turn.code === "llm.interactive.no_compaction_required") return "没有可压缩的上下文";
  if (turn.code === "llm.interactive.compacting") return "正在压缩上下文";
  if (turn.code === "llm.interactive.tool_arguments_repairing") return "工具参数有误，模型正在修正";
  if (turn.code === "llm.interactive.reply_repairing.tool_arguments_truncated") return "模型因长度限制未完成工具回复，正在改用较小步骤";
  if (turn.code === "llm.interactive.reply_repairing.tool_arguments_too_large") return "工具参数超过工作台单次大小限制，模型正在缩小步骤";
  if (turn.code === "llm.interactive.reply_repairing.tool_loop") return "已拦下无进展的重复工具调用，模型正在校对";
  if (turn.code?.startsWith("llm.interactive.reply_repairing.")) return "模型正在修正回复";
  if (turn.state === "failed") {
    if (turn.code === "llm.interactive.external_cli_invalid_prompt") return "这条消息超出官方 CLI 的文本输入限制。";
    if (turn.code === "llm.interactive.external_cli_not_started" || turn.code === "llm.interactive.external_cli_disabled" ||
        turn.code === "llm.interactive.external_cli_not_installed") return "官方命令行助手（CLI）未能启动。请在「模型设置（星核熔炉）→ 接入命令行助手（CLI）」中检查设置。";
    if (turn.code === "llm.interactive.external_cli_timed_out") return "官方 CLI 超时，未交付最终回复。";
    if (turn.code?.startsWith("llm.interactive.external_cli_")) return "官方 CLI 未交付最终回复。";
    if (turn.code === "llm.provider_context_length_unsupported") {
      return "模型渠道拒绝了本轮输入长度。请缩短消息或附件，或切换到支持更长输入的模型渠道。";
    }
    if (turn.code === "llm.interactive.channel_context_limit_reached") {
      return "本轮输入超过当前模型渠道的可用预算。请缩短消息或附件，或切换到支持更长输入的模型渠道。";
    }
    if (turn.code === "llm.interactive.context_limit_reached") {
      if (context?.capacity === undefined && context?.window_source === "unknown" && interactiveTurnKey(context) === interactiveTurnKey(turn)) {
        return "该轮按旧版保守预算停止。可以在此会话重新发送。";
      }
      return "本轮输入超过对话窗口的可用预算。请缩短消息或附件，或压缩历史后再试。";
    }
    if (turn.code === "llm.interactive.step_limit_reached") return "这一轮已达模型调用步数上限，未能完成。后续消息另起一轮。";
    if (turn.code === "llm.workbench.channels.unavailable") return "工作台无法确认本轮模型渠道可用，回复已停止。";
    if (turn.code === "llm.workbench.channels.revoked") return "渠道校验未通过";
    if (turn.code === "llm.provider_response_failed") return "模型响应无法使用";
    if (turn.code === "llm.interactive.response_invalid.tool_arguments_json") return "工具参数 JSON 格式有误，未执行该调用";
    if (turn.code === "llm.interactive.response_invalid.tool_arguments_truncated") return "模型因长度限制未完成工具回复，未执行该调用";
    if (turn.code === "llm.interactive.response_invalid.tool_arguments_too_large") return "工具参数超过工作台单次大小限制，未执行该调用";
    if (turn.code === "llm.interactive.response_invalid.tool_arguments_schema") return "工具参数不符合工具要求，未执行该调用";
    if (turn.code === "llm.interactive.response_invalid.multiple_calls") return "模型一次返回了多个工具调用，未执行这些调用";
    if (turn.code === "llm.interactive.response_invalid.tool_loop") return "模型校对后仍重复同一工具调用，未执行该调用";
    if (turn.code === "llm.interactive.response_invalid" || turn.code?.startsWith("llm.interactive.response_invalid.")) return "模型回复格式不符，未执行其中的工具调用";
    if (turn.code === "llm.interactive.final_reply_missing") return "模型只返回了进度，未给出最终回复";
    if (turn.code === "llm.interactive.response_incomplete" || turn.code === "llm.provider_response_incomplete") return "模型回复不完整";
    if (turn.code === "llm.interactive.sequence_catalog_changed") {
      return (turn.sequence_failure_source === undefined ? undefined : sequenceFailureLabels[turn.sequence_failure_source])
        ?? "工作台无法确认本轮工具目录仍然有效，已停止本轮。";
    }
    if (turn.code === "llm.interactive.sequence_skill_unavailable") {
      return (turn.sequence_failure_source === undefined ? undefined : sequenceFailureLabels[turn.sequence_failure_source])
        ?? "工作台无法确认本轮技能仍可用，已停止本轮。";
    }
    if (turn.code === "llm.interactive.plugin_material_changed") return "插件材料已变化，本轮操作已停止";
    if (turn.code === "llm.request_cancelled") return "模型结果未能接收";
    if (turn.code === "conversation.framework.agent_arguments_invalid") return "子智能体参数有误";
    if (turn.code === "conversation.framework.binding_denied") return "会话授权已变化，操作无法继续";
  }
  return interactiveTurnLabels[turn.state];
}

export function InteractiveTurnActivity({ turn, hasFinalReply, context, recordKey }: Readonly<{
  turn: InteractiveTurn; hasFinalReply: boolean; context?: InteractiveContext | undefined; recordKey?: string;
}>) {
  const waiting = turn.state === "waiting_model";
  const historicalRepair = recordKey !== undefined && isInteractiveReplyRepair(turn);
  const busy = !historicalRepair && (turn.state === "queued" || isInteractiveTurnActive(turn));
  const error = isInteractiveTurnIssue(turn);
  const completed = turn.state === "completed" && turn.code == null;
  const [elapsed, setElapsed] = useState(0);
  useEffect(() => {
    if (!waiting || !busy) return;
    const started = performance.now();
    const timer = window.setInterval(() => setElapsed(Math.floor((performance.now() - started) / 1_000)), 5_000);
    return () => window.clearInterval(timer);
  }, [waiting, busy]);
  return <p className="interactive-turn-activity" data-error={error} data-completed={completed && hasFinalReply} title={turn.code ?? undefined}
    data-interactive-record={recordKey} tabIndex={recordKey === undefined ? undefined : -1}>
    {error || historicalRepair ? <CircleAlert size={15} aria-hidden="true" /> : busy ? <LoaderCircle className="spin" size={15} aria-hidden="true" />
      : completed && hasFinalReply ? <Check size={15} aria-hidden="true" /> : null}
    <span role={recordKey === undefined ? error ? "alert" : "status" : undefined}>
      {historicalRepair ? turn.code === "llm.interactive.tool_arguments_repairing" ? "工具参数有误，已请求模型修正"
        : turn.code === "llm.interactive.reply_repairing.tool_arguments_truncated" ? "模型因长度限制未完成工具回复，已请求模型缩小步骤"
        : turn.code === "llm.interactive.reply_repairing.tool_arguments_too_large" ? "工具参数超过工作台单次大小限制，已请求模型缩小步骤"
        : turn.code === "llm.interactive.reply_repairing.tool_loop" ? "已拦下无进展的重复工具调用，并请求模型校对" : "模型回复有误，已请求修正"
        : completed && !hasFinalReply ? "本轮已结束，未收到最终回复" : interactiveTurnStatus(turn, context)}
      {turn.continuable === true ? " · 等待插话接续" : null}</span>
    {busy && waiting && elapsed > 0 ? <time dateTime={`PT${elapsed}S`} aria-hidden="true"> · 已等 {elapsed} 秒</time> : null}
  </p>;
}

type ToolItem = Extract<InteractiveTranscriptRow, { kind: "tool" }>;
type RenderOriginals = (key: string, allowDelivery: boolean) => ReactNode;
function toolItem({ key, tool }: ToolItem, renderOriginals?: RenderOriginals, attemptId?: string): ReactNode {
  const failedCommand = tool.command_exit_code !== undefined && tool.command_exit_code !== 0;
  return <div key={key} className="interactive-tool-row" data-interactive-record={key} data-error={failedCommand} tabIndex={-1}>
    <Wrench size={13} aria-hidden="true" />
    <span>{interactiveToolLabel(tool.descriptor_ref)}</span>
    <small>{tool.command_exit_code === undefined ? tool.reason_code === undefined ? toolLabels[tool.state] : denialLabels[tool.reason_code]
      : `${failedCommand ? "命令失败" : "命令成功"} · 退出码 ${tool.command_exit_code}`}</small>
    <details className="interactive-tool-reference">
      <summary title="查看工具标识" aria-label="查看工具标识"><Info size={13} aria-hidden="true" /></summary>
      <code dir="ltr">{tool.descriptor_ref}</code>
    </details>
    {renderOriginals?.(key, false)}
    {attemptId && tool.state === "completed" && <ComputerUsePreviews
      turnId={tool.turn_id} turnEpoch={tool.turn_epoch} attemptId={attemptId} />}
  </div>;
}

function roundDuration(ms: number): string {
  const seconds = Math.floor(ms / 1_000);
  if (seconds === 0) return "不到 1 秒";
  const hours = Math.floor(seconds / 3_600);
  const minutes = Math.floor(seconds / 60) % 60;
  return [hours > 0 ? `${hours} 小时` : "", minutes > 0 ? `${minutes} 分钟` : "", seconds % 60 > 0 ? `${seconds % 60} 秒` : ""]
    .filter(Boolean).join(" ");
}

export function InteractiveActiveTools({ rows, onOpen }: Readonly<{
  rows: readonly ToolItem[]; onOpen: (key: string) => boolean;
}>) {
  const latest = rows.at(-1);
  if (latest === undefined) return null;
  const { tool } = latest;
  return <div className="interactive-session__active-tools">
    <button type="button" className="interactive-session__control" onClick={() => { onOpen(latest.key); }}>
      <ChevronRight size={13} aria-hidden="true" /><span>{interactiveToolLabel(tool.descriptor_ref)}</span><small>{toolLabels[tool.state]}</small>
    </button>
    {rows.length > 1 ? <small>另有 {rows.length - 1} 个待结算工具</small> : null}
  </div>;
}

const tokens = new Intl.NumberFormat("zh-CN");
const retainedInputShare = new Intl.NumberFormat("zh-CN", { style: "percent", maximumFractionDigits: 1 });
function compactionText(row: Extract<InteractiveTranscriptRow, { kind: "compaction" }>, turns?: ReadonlyMap<string, InteractiveTurn>) {
  const { compaction } = row;
  if (compaction.state === "completed") return "上下文已压缩 · 整包输入估算 " + tokens.format(compaction.before_tokens) +
    " → " + tokens.format(compaction.after_tokens) + " tokens" + (compaction.before_tokens > 0
      ? "（本步整包保留约 " + retainedInputShare.format(compaction.after_tokens / compaction.before_tokens) + "）" : "");
  if (compaction.state === "failed") return compaction.code === "llm.interactive.compaction_cancelled"
    ? "上下文压缩已取消" : "上下文压缩失败（" + compaction.code + "）";
  const turn = turns?.get(interactiveTurnKey(compaction));
  return turn === undefined || turn.state === "queued" || isInteractiveTurnActive(turn)
    ? "正在压缩上下文" : turn.state === "interrupted" ? "上下文压缩已中止" : "上下文压缩结果未确认";
}

function MessageAuthor({ self, source, userAvatar, children }: Readonly<{ self: boolean;
  source?: InteractiveFinalRow["message"]["inputSource"]; userAvatar?: ReactNode; children?: ReactNode }>) {
  const name = self ? "我" : source === "beichen" ? "北辰中枢（AI）代答" : source === "unconfirmed" ? "会话输入" : "工作台";
  const avatar = source !== undefined ? null : <span className="interactive-message__avatar" aria-hidden="true">{self ? userAvatar ?? <User size={13} /> :
    <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
      <path d="M5 11 4.5 4l5 3a9 9 0 0 1 5 0l5-3-.5 7a7 7 0 1 1-14 0Z" />
      <path d="M9 12h.01m5.99 0h.01M11 15l1 1 1-1M3 14l3 1m12 0 3-1m-18 3h3m12 0h3" />
    </svg>}</span>;
  return <header className="interactive-message__author">
    {self ? null : avatar}<strong>{name}</strong>{children}{self ? avatar : null}
  </header>;
}

export function InteractiveMessages({ rows, turns, rounds, rowOffset = 0, attachments, onOpenAttachment, steerCoverage, onRetrieveSteer, expressionScope, onFollowUp, timing,
  renderApproval, renderQuestion, userAvatar, agents, onOpenAgents, renderOriginals, originalDeliveryKeys, renderDeliveries, citationsForMessage, finalActions }: Readonly<{
  rows: readonly InteractiveTranscriptRow[];
  turns?: ReadonlyMap<string, InteractiveTurn>;
  rounds?: readonly InteractiveCompletedRound[];
  rowOffset?: number;
  attachments?: ReadonlyMap<string, InteractiveAttachment>;
  onOpenAttachment?: (id: string) => void;
  steerCoverage?: boolean;
  onRetrieveSteer?: (key: string) => void;
  expressionScope?: string;
  timing?: ReadonlyMap<string, InteractiveTimingSegment>;
  onFollowUp?: ((text: string) => void) | undefined;
  renderApproval?: (row: InteractiveApprovalRow) => ReactNode;
  renderQuestion?: (row: Extract<InteractiveTranscriptRow, { kind: "question" }>) => ReactNode;
  renderOriginals?: RenderOriginals;
  originalDeliveryKeys?: ReadonlySet<string>;
  renderDeliveries?: (key: string, place?: (ref: string, node: ReactNode) => boolean) => ReactNode;
  citationsForMessage?: (key: string, rawText: string) => ConversationCitationProjection | undefined;
  userAvatar?: ReactNode;
  agents?: readonly InteractiveAgent[] | undefined;
  onOpenAgents?: (() => void) | undefined;
  finalActions?: (row: InteractiveFinalRow, text: string) => ReactNode;
}>) {
  const agentById = new Map(agents?.map((agent) => [agent.agent_uid, agent]));
  const renderedChildren = new Set<string>();
  const attempts = new Map<string, string>();
  for (const span of timing?.values() ?? []) {
    if (span.kind === "tool" && !span.lane_agent_uid && span.state === "completed" && span.outcome === "succeeded" &&
        span.tool_effect_id && span.tool_attempt_id) {
      attempts.set(interactiveTurnKey(span) + "/" + span.tool_effect_id, span.tool_attempt_id);
    }
  }
  function messageContent({ key, message }: InteractiveFinalRow, allowDelivery: boolean) {
    const assistant = message.role === "assistant";
    const finished = assistant && message.complete && !message.missingStart;
    const expressive = expressionScope !== undefined && assistant && !message.missingStart && message.channel !== "commentary";
    const media = expressive && finished ? conversationMediaSlots([message.text]) : undefined;
    const deliveries = finished ? renderDeliveries?.(key, media?.place) : null;
    return <>
      <ConversationContentBody legacyText={message.text} assistant={assistant}
        expression={expressive
          ? { identity: expressionScope + "/" + key, streaming: !finished, media: media?.slots[0], onFollowUp: finished ? onFollowUp : undefined } : undefined}
        citations={finished ? citationsForMessage?.(key, message.text) : undefined} />
      {finished ? renderOriginals?.(key, allowDelivery) : null}
      {deliveries}
      {message.attachmentIds.length === 0 ? null : <ul className="interactive-message-attachments" aria-label="消息附件">
        {message.attachmentIds.map((id, index) => {
          const file = attachments?.get(id);
          const label = file?.name ?? `附件 ${index + 1}`;
          return <li key={id}><ConversationFileTarget attachment={{ kind: "workbench", id }} name={label}><ConversationDeliveryCard displayName={label}
            {...(file === undefined ? {} : { sizeBytes: file.size })}
            {...(onOpenAttachment === undefined ? {} : { onOpen: () => onOpenAttachment(id), actionLabel: label })} /></ConversationFileTarget></li>;
        })}
      </ul>}
    </>;
  }
  function renderRow(row: InteractiveTranscriptRow, summary?: readonly InteractiveFinalRow[]): ReactNode {
    if (row.kind === "reasoning") return null;
    if (row.kind === "tool") {
      if (row.tool.descriptor_ref === interactiveAgentToolRef) {
        const uid = row.tool.child_agent_uid;
        const agent = uid === undefined ? undefined : agentById.get(uid);
        if (uid !== undefined && agent !== undefined && !renderedChildren.has(uid)) {
          renderedChildren.add(uid);
          return <div key={row.key} data-interactive-record={row.key} tabIndex={-1}>
            <InteractiveAgentLine agent={agent} {...(onOpenAgents === undefined ? {} : { onOpen: onOpenAgents })} />
          </div>;
        }
      }
      return toolItem(row, renderOriginals, attempts.get(interactiveTurnKey(row.tool) + "/" + row.tool.effect_id));
    }
    if (row.kind === "turn_issue") {
      return <InteractiveTurnActivity key={row.key} turn={row.turn} hasFinalReply={false} context={row.context} recordKey={row.key} />;
    }
    if (row.kind === "approval") return renderApproval === undefined ? null : <Fragment key={row.key}>{renderApproval(row)}</Fragment>;
    if (row.kind === "question") return renderQuestion === undefined ? null : <Fragment key={row.key}>{renderQuestion(row)}</Fragment>;
    if (row.kind === "plugin_notice") {
      return <div className="interactive-transcript__activity" key={row.key} title={`${row.notice.plugin_id} · ${row.notice.plugin_version}`}>
        <Puzzle size={14} aria-hidden="true" /><span>{row.notice.plugin_id}：{row.notice.label}</span>
      </div>;
    }
    if (row.kind === "compaction") {
      return <div className="interactive-transcript__activity" key={row.key} data-compaction={row.compaction.state}>
        <ChevronsDownUp size={14} aria-hidden="true" />{compactionText(row, turns)}
      </div>;
    }
    if (row.kind === "steer") {
      const status = steerCoverage === false && row.status !== "included" ? "unknown" : row.status;
      const label = status === "included" ? "插话已记入本轮记录" : status === "not_included" ? "本轮结束前未纳入插话"
        : status === "accepted" ? "插话已接纳，等待纳入" : "插话纳入状态未确认";
      return <Fragment key={row.key}><div className="interactive-transcript__activity" data-interactive-record={row.key} tabIndex={-1}>
        <CornerUpRight size={14} aria-hidden="true" />{label}
      </div>
      {status === "included" ? null : <article className="conversation-module__message interactive-message" data-self="true">
        <MessageAuthor self userAvatar={userAvatar} />
        <ConversationContentBody legacyText={row.receipt.text} />
        <InteractiveMessageActions text={row.receipt.text} />
        {status === "not_included" && onRetrieveSteer !== undefined ? <button type="button" className="interactive-session__control"
          onClick={() => onRetrieveSteer(row.key)}><Undo2 size={14} aria-hidden="true" />取回到草稿</button> : null}
      </article>}</Fragment>;
    }
    const { message } = row;
    const final = summary !== undefined;
    const userInput = message.role === "user";
    const self = userInput && message.inputSource === undefined;
    const turn = turns?.get(interactiveTurnKey(message));
    const generating = !message.complete && message.nextPart === 0 && !userInput && (turn === undefined || isInteractiveTurnActive(turn));
    const status = message.missingStart ? "消息前段未加载" : message.complete ? null : generating ? "生成中" : "未完结";
    const canCopyMessage = message.complete && !message.missingStart && (userInput || (message.channel !== "commentary" && message.text.trim() !== ""));
    const allowDelivery = final || (turn?.state === "completed" && (message.channel === undefined || message.channel === "final_answer") &&
      (turn.final_item_id === undefined || (turn.code === null && turn.final_item_id === (message.item_id ?? message.message_id))));
    return <article key={row.key} className={self ? "conversation-module__message interactive-message" : "interactive-message"}
      data-self={self} data-channel={final ? "final_answer" : message.channel}
      data-interactive-record={row.key} tabIndex={-1}>
      <MessageAuthor self={self} source={message.inputSource} userAvatar={userAvatar}>
        {final ? <small>最终回答</small> : message.channel === "partial_answer" && message.complete ? <small>阶段性答复</small> : null}
        {status === null ? null : <small>{status}</small>}</MessageAuthor>
      {summary?.slice(0, -1).map((item) => <div key={item.key} data-interactive-record={item.key} tabIndex={-1}>
        {messageContent(item, false)}
      </div>)}
      {messageContent(row, allowDelivery)}
      {summary !== undefined ? finalActions?.(row, summary.map((item) => item.message.text).join("\n\n"))
        : canCopyMessage ? <InteractiveMessageActions text={message.text} /> : null}
    </article>;
  }
  const output: ReactNode[] = [];
  const end = rowOffset + rows.length;
  const at = (index: number) => rows[index - rowOffset]!;
  const visible = (index: number) => index >= rowOffset && index < end;
  const disclosures = new Map<number, { round: InteractiveCompletedRound; work: number[]; summary?: InteractiveFinalRow[] }>();
  const folded = new Set<number>();
  for (const round of rounds ?? []) {
    if (round.last < rowOffset || round.first >= end) continue;
    // Long rounds can exceed the render window. Only disclose this page's records, without pulling in the rest.
    const work = round.workIndexes.filter((index) => {
      if (!visible(index)) return false;
      const row = at(index);
      if (originalDeliveryKeys?.has(row.key)) return false;
      const agent = row.kind === "tool" && row.tool.child_agent_uid !== undefined ? agentById.get(row.tool.child_agent_uid) : undefined;
      return agent === undefined || agent.state === "completed";
    });
    const final = round.finalIndex !== undefined && visible(round.finalIndex) ? round.finalIndex : undefined;
    const anchor = final ?? work.at(-1);
    if (anchor === undefined) continue;
    const summaryIndexes = final !== undefined && round.summaryIndexes?.every(visible) ? round.summaryIndexes : undefined;
    const summary = summaryIndexes?.map(at).filter((row): row is InteractiveFinalRow => row.kind === "message");
    for (const index of work) folded.add(index);
    for (const index of summaryIndexes ?? []) if (index !== final) folded.add(index);
    disclosures.set(anchor, { round, work, ...(summary === undefined ? {} : { summary }) });
  }
  for (let index = rowOffset; index < end; index++) {
    const disclosure = disclosures.get(index);
    if (disclosure !== undefined) {
      const { round, work } = disclosure;
      const details = work.map((position) => renderRow(at(position))).filter((item) => item !== null && item !== undefined);
      if (details.length > 0) {
        const duration = visible(round.last) ? round.workingMs : undefined;
        const summaryKey = at(work.at(-1)!).key;
        output.push(<details key={`round/${round.key}`} className="interactive-activity-group interactive-activity-group--round">
          <summary data-interactive-anchor={summaryKey}><ChevronRight size={14} aria-hidden="true" />
            {duration === undefined ? "工作记录" : `用时 ${roundDuration(duration)}`}</summary>
          <div className="interactive-activity-group__details">{details}</div>
        </details>);
      }
    }
    if (!folded.has(index)) output.push(renderRow(at(index), disclosure?.summary));
  }
  return <div className="interactive-transcript" aria-label="会话消息">{output}</div>;
}
