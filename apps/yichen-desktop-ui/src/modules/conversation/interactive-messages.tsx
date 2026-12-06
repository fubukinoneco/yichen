import { Check, ChevronRight, ChevronsDownUp, CircleAlert, CornerUpRight, LoaderCircle, Puzzle, Undo2, User, Wrench } from "lucide-react";
import { Fragment, useEffect, useState, type ReactNode } from "react";
import { ConversationContentBody } from "../../ai/conversation-content.js";
import { ConversationDeliveryCard } from "../../ai/conversation-delivery-card.js";
import { ConversationFileTarget } from "../../ai/conversation-targets.js";
import type { InteractiveAttachment } from "../../platform/interactive-attachment-runtime.js";
import type { InteractiveContext } from "../../platform/interactive-context.js";
import type { InteractiveAgent, InteractiveDenialReason, InteractiveToolState, InteractiveTurn, InteractiveTurnState } from "../../platform/interactive-conversation-runtime.js";
import { InteractiveAgentLine, interactiveAgentToolRef } from "./interactive-agents.js";
import { InteractiveMessageActions } from "./interactive-message-actions.js";
import type { InteractiveCompletedRound } from "./interactive-rounds.js";
import { interactiveTurnKey, isInteractiveReplyRepair, isInteractiveTurnActive, isInteractiveTurnIssue, type InteractiveApprovalRow, type InteractiveTranscriptRow } from "./interactive-transcript.js";

const toolLabels: Readonly<Record<InteractiveToolState | "proposed", string>> = {
  proposed: "待调度",
  waiting_approval: "等待审批", running: "执行中", completed: "已完成", failed: "失败", denied: "未获批准", unknown: "结果未确认",
};
const denialLabels: Readonly<Record<InteractiveDenialReason, string>> = {
  protected_path: "受保护路径，未执行",
  backup_required: "原文件超出当前可备份范围，未执行覆盖",
  approval_denied: "真人已拒绝，未执行",
  approval_expired: "审批已到期，未执行",
  approval_invalidated: "原审批已失效，未执行",
  policy_denied: "当前权限或策略不允许，未执行",
  plugin_policy_denied: "本轮选用的插件限制了此工具，未执行",
};
export const interactiveTurnLabels: Readonly<Record<InteractiveTurnState, string>> = {
  queued: "排队中", running: "运行中", waiting_model: "等待模型", waiting_tool: "等待工具", waiting_approval: "等待审批",
  cancelling: "正在停止", completed: "已完成", failed: "失败", interrupted: "已停止", unknown: "结果未确认",
};
export function interactiveTurnStatus(turn: InteractiveTurn, context?: InteractiveContext): string {
  if (turn.code === "llm.interactive.no_compaction_required") return "没有可压缩的上下文";
  if (turn.code === "llm.interactive.compacting") return "正在压缩上下文";
  if (turn.code === "llm.interactive.tool_arguments_repairing") return "工具参数有误，模型正在修正";
  if (turn.code === "llm.interactive.reply_repairing.tool_arguments_truncated") return "模型因长度限制未完成工具回复，正在改用较小步骤";
  if (turn.code === "llm.interactive.reply_repairing.tool_arguments_too_large") return "工具参数超过工作台单次大小限制，模型正在缩小步骤";
  if (turn.code === "llm.interactive.reply_repairing.tool_loop") return "已拦下无进展的重复工具调用，模型正在校对";
  if (turn.code?.startsWith("llm.interactive.reply_repairing.")) return "模型正在修正回复";
  if (turn.state === "failed") {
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
    if (turn.code === "llm.interactive.sequence_catalog_changed") return "工作台无法确认本轮工具目录仍然有效，已停止本轮。";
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
function toolItem({ key, tool }: ToolItem, renderOriginals?: RenderOriginals): ReactNode {
  const failedCommand = tool.command_exit_code !== undefined && tool.command_exit_code !== 0;
  return <div key={key} className="interactive-tool-row" data-interactive-record={key} data-error={failedCommand} tabIndex={-1}>
    <Wrench size={13} aria-hidden="true" />
    <span>{tool.descriptor_ref}</span>
    <small>{tool.command_exit_code === undefined ? tool.reason_code === undefined ? toolLabels[tool.state] : denialLabels[tool.reason_code]
      : `${failedCommand ? "命令失败" : "命令成功"} · 退出码 ${tool.command_exit_code}`}</small>
    {renderOriginals?.(key, false)}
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
      <ChevronRight size={13} aria-hidden="true" /><span>{tool.descriptor_ref}</span><small>{toolLabels[tool.state]}</small>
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

function MessageAuthor({ self, userAvatar, children }: Readonly<{ self: boolean; userAvatar?: ReactNode; children?: ReactNode }>) {
  const avatar = <span className="interactive-message__avatar" aria-hidden="true">{self ? userAvatar ?? <User size={13} /> :
    <svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
      <path d="M5 11 4.5 4l5 3a9 9 0 0 1 5 0l5-3-.5 7a7 7 0 1 1-14 0Z" />
      <path d="M9 12h.01m5.99 0h.01M11 15l1 1 1-1M3 14l3 1m12 0 3-1m-18 3h3m12 0h3" />
    </svg>}</span>;
  return <header className="interactive-message__author">
    {self ? null : avatar}<strong>{self ? "我" : "工作台"}</strong>{children}{self ? avatar : null}
  </header>;
}

type FinalRow = InteractiveCompletedRound["final"];
export function InteractiveMessages({ rows, turns, rounds, rowOffset = 0, attachments, onOpenAttachment, steerCoverage, onRetrieveSteer,
  renderApproval, userAvatar, agents, onOpenAgents, renderOriginals, renderDeliveries, finalActions }: Readonly<{
  rows: readonly InteractiveTranscriptRow[];
  turns?: ReadonlyMap<string, InteractiveTurn>;
  rounds?: readonly InteractiveCompletedRound[];
  rowOffset?: number;
  attachments?: ReadonlyMap<string, InteractiveAttachment>;
  onOpenAttachment?: (id: string) => void;
  steerCoverage?: boolean;
  onRetrieveSteer?: (key: string) => void;
  renderApproval?: (row: InteractiveApprovalRow) => ReactNode;
  renderOriginals?: RenderOriginals;
  renderDeliveries?: (key: string) => ReactNode;
  userAvatar?: ReactNode;
  agents?: readonly InteractiveAgent[] | undefined;
  onOpenAgents?: (() => void) | undefined;
  finalActions?: (row: FinalRow, text: string) => ReactNode;
}>) {
  const agentById = new Map(agents?.map((agent) => [agent.agent_uid, agent]));
  const renderedChildren = new Set<string>();
  function renderRow(row: InteractiveTranscriptRow, summary?: InteractiveCompletedRound["summary"]): ReactNode {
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
      return toolItem(row, renderOriginals);
    }
    if (row.kind === "turn_issue") {
      return <InteractiveTurnActivity key={row.key} turn={row.turn} hasFinalReply={false} context={row.context} recordKey={row.key} />;
    }
    if (row.kind === "approval") return <Fragment key={row.key}>{renderApproval?.(row)}</Fragment>;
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
    const self = message.role === "user";
    const turn = turns?.get(interactiveTurnKey(message));
    const generating = !message.complete && message.nextPart === 0 && !self && (turn === undefined || isInteractiveTurnActive(turn));
    const status = message.complete ? null : generating ? "生成中" : "未完结";
    const body = <>
      {summary?.slice(0, -1).map((item) => <div key={item.key} data-interactive-record={item.key} tabIndex={-1}>
        <ConversationContentBody legacyText={item.message.text} />{renderOriginals?.(item.key, false)}
      </div>)}
      <ConversationContentBody legacyText={message.text} />
      {self || !message.complete ? null : renderOriginals?.(row.key, final ||
        (turn?.final_item_id === undefined && (message.channel === undefined || message.channel === "final_answer") && turn?.state === "completed"))}
      {self || !message.complete ? null : renderDeliveries?.(row.key)}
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
    return <article key={row.key} className="conversation-module__message interactive-message" data-self={self} data-channel={final ? "final_answer" : message.channel}
      data-interactive-record={row.key} tabIndex={-1}>
      <MessageAuthor self={self} userAvatar={userAvatar}>
        {final ? <small>最终回答</small> : message.channel === "partial_answer" && message.complete ? <small>阶段性答复</small> : null}
        {status === null ? null : <small>{status}</small>}</MessageAuthor>
      {body}
      {self && message.complete ? <InteractiveMessageActions text={message.text} /> : summary === undefined ? null
        : finalActions?.(row, summary.map((item) => item.message.text).join("\n\n"))}
    </article>;
  }
  const output: ReactNode[] = [];
  const finals = new Map<number, InteractiveCompletedRound>();
  const folded = new Set<number>();
  for (const round of rounds ?? []) {
    if (round.first < rowOffset || round.last >= rowOffset + rows.length) continue;
    finals.set(round.finalIndex, round);
    for (const index of round.workIndexes) folded.add(index);
    for (const index of round.summaryIndexes) if (index !== round.finalIndex) folded.add(index);
  }
  for (let index = 0; index < rows.length; index++) {
    const absolute = index + rowOffset;
    if (folded.has(absolute)) continue;
    const row = rows[index]!;
    const round = finals.get(absolute);
    if (round === undefined) {
      output.push(renderRow(row));
      continue;
    }
    const work = round.workIndexes.map((position) => renderRow(rows[position - rowOffset]!)).filter((item) => item !== null && item !== undefined);
    output.push(<Fragment key={`round/${row.key}`}>
      {work.length > 0 || round.workingMs !== undefined ? <details className="interactive-activity-group interactive-activity-group--round">
        <summary><ChevronRight size={14} aria-hidden="true" />{round.workingMs === undefined ? "工作记录" : `用时 ${roundDuration(round.workingMs)}`}</summary>
        <div className="interactive-activity-group__details">{work}</div>
      </details> : null}
      {renderRow(round.final, round.summary)}
    </Fragment>);
  }
  return <div className="interactive-transcript" aria-label="会话消息">{output}</div>;
}
